//! Checking ECDSA signatures on the NIST curves P-256 and P-384 (FIPS
//! 186-4), which most certificates for big sites now use, and ECDH key
//! exchange on both (for servers that don't do X25519). Points are kept in
//! Jacobian coordinates, numbers in Montgomery form.

use alloc::vec::Vec;

use crate::bignum::{Big, Modulus};
use crate::der::Reader;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Curve {
    P256,
    P384,
}

struct Parameters {
    p: Big,
    n: Big,
    b: Big,
    gx: Big,
    gy: Big,
    size: usize,
}

impl Curve {
    fn parameters(self) -> Parameters {
        let h = Big::from_hex;
        match self {
            Curve::P256 => Parameters {
                p: h("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
                n: h("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
                b: h("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b"),
                gx: h("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"),
                gy: h("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
                size: 32,
            },
            Curve::P384 => Parameters {
                p: h("fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff"),
                n: h("ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973"),
                b: h("b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef"),
                gx: h("aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7"),
                gy: h("3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f"),
                size: 48,
            },
        }
    }

    /// How many bytes a coordinate takes.
    pub fn size(self) -> usize {
        self.parameters().size
    }
}

/// A point in Jacobian coordinates (x = X/Z², y = Y/Z³); Z = 0 is the
/// point at infinity.
#[derive(Clone)]
struct Point {
    x: Vec<u64>,
    y: Vec<u64>,
    z: Vec<u64>,
}

struct Field {
    m: Modulus,
}

impl Field {
    fn zero(&self, a: &[u64]) -> bool {
        a.iter().all(|&limb| limb == 0)
    }

    fn times(&self, a: &[u64], k: usize) -> Vec<u64> {
        let mut sum = a.to_vec();
        for _ in 1..k {
            sum = self.m.add(&sum, a);
        }
        sum
    }

    fn square(&self, a: &[u64]) -> Vec<u64> {
        self.m.mul(a, a)
    }

    /// 2P, for a = -3 ("dbl-2001-b").
    fn double(&self, p: &Point) -> Point {
        let m = &self.m;
        if self.zero(&p.z) || self.zero(&p.y) {
            return Point { x: p.x.clone(), y: p.y.clone(), z: vec_zero(m.limbs()) };
        }
        let delta = self.square(&p.z);
        let gamma = self.square(&p.y);
        let beta = m.mul(&p.x, &gamma);
        let alpha = self.times(&m.mul(&m.sub(&p.x, &delta), &m.add(&p.x, &delta)), 3);
        let x = m.sub(&self.square(&alpha), &self.times(&beta, 8));
        let z = m.sub(&m.sub(&self.square(&m.add(&p.y, &p.z)), &gamma), &delta);
        let y = m.sub(&m.mul(&alpha, &m.sub(&self.times(&beta, 4), &x)), &self.times(&self.square(&gamma), 8));
        Point { x, y, z }
    }

    /// P + Q ("add-2007-bl").
    fn add(&self, p: &Point, q: &Point) -> Point {
        let m = &self.m;
        if self.zero(&p.z) {
            return q.clone();
        }
        if self.zero(&q.z) {
            return p.clone();
        }
        let z1z1 = self.square(&p.z);
        let z2z2 = self.square(&q.z);
        let u1 = m.mul(&p.x, &z2z2);
        let u2 = m.mul(&q.x, &z1z1);
        let s1 = m.mul(&m.mul(&p.y, &q.z), &z2z2);
        let s2 = m.mul(&m.mul(&q.y, &p.z), &z1z1);
        let h = m.sub(&u2, &u1);
        let r = self.times(&m.sub(&s2, &s1), 2);
        if self.zero(&h) {
            return if self.zero(&r) { self.double(p) } else { Point { x: p.x.clone(), y: p.y.clone(), z: vec_zero(m.limbs()) } };
        }
        let i = self.square(&self.times(&h, 2));
        let j = m.mul(&h, &i);
        let v = m.mul(&u1, &i);
        let x = m.sub(&m.sub(&self.square(&r), &j), &self.times(&v, 2));
        let y = m.sub(&m.mul(&r, &m.sub(&v, &x)), &self.times(&m.mul(&s1, &j), 2));
        let z = m.mul(&m.sub(&m.sub(&self.square(&m.add(&p.z, &q.z)), &z1z1), &z2z2), &h);
        Point { x, y, z }
    }

    /// A public key's point (04, then x, then y), if it's on the curve:
    /// y² = x³ - 3x + b.
    fn point(&self, params: &Parameters, bytes: &[u8]) -> Option<Point> {
        let size = params.size;
        if bytes.len() != 1 + 2 * size || bytes[0] != 4 {
            return None;
        }
        let (x, y) = (Big::from_be_bytes(&bytes[1..1 + size]), Big::from_be_bytes(&bytes[1 + size..]));
        if x >= params.p || y >= params.p {
            return None;
        }
        let m = &self.m;
        let (x, y, b) = (self.from(&x)?, self.from(&y)?, self.from(&params.b)?);
        let right = m.add(&m.sub(&m.mul(&self.square(&x), &x), &self.times(&x, 3)), &b);
        (self.square(&y) == right).then(|| Point { x, y, z: m.one() })
    }

    /// A number (less than p) in Montgomery form.
    fn from(&self, value: &Big) -> Option<Vec<u64>> {
        Some(self.m.to_montgomery(&self.m.reduce(value)?))
    }

    /// The point's x and y (X/Z², Y/Z³) as `size` bytes each; `None` for
    /// the point at infinity.
    fn affine(&self, p: &Point, size: usize) -> Option<(Vec<u8>, Vec<u8>)> {
        if self.zero(&p.z) {
            return None;
        }
        let m = &self.m;
        let z_inverse = m.inverse(&p.z);
        let z2 = self.square(&z_inverse);
        let x = Big(m.from_montgomery(&m.mul(&p.x, &z2)));
        let y = Big(m.from_montgomery(&m.mul(&p.y, &m.mul(&z2, &z_inverse))));
        Some((x.to_be_bytes(size), y.to_be_bytes(size)))
    }

    /// k·P, by doubling and adding. It adds at every bit, keeping the sum
    /// only where k has a 1, so the steps don't follow k's bits (though
    /// the arithmetic under them isn't constant-time).
    fn multiply(&self, p: &Point, k: &Big, bits: usize) -> Point {
        let limbs = self.m.limbs();
        let mut sum = Point { x: vec_zero(limbs), y: vec_zero(limbs), z: vec_zero(limbs) };
        for i in (0..bits).rev() {
            sum = self.double(&sum);
            let added = self.add(&sum, p);
            if k.bit(i) {
                sum = added;
            }
        }
        sum
    }
}

/// For an ECDH key exchange: the curve, and our secret (as long as the
/// curve's numbers) taken mod n. `None` if it's the wrong length, or (in
/// the impossibly rare case) 0.
fn ecdh_scalar(curve: Curve, secret: &[u8]) -> Option<(Parameters, Field, Big)> {
    let params = curve.parameters();
    if secret.len() != params.size {
        return None;
    }
    let field = Field { m: Modulus::new(&params.p)? };
    let k = Big(Modulus::new(&params.n)?.reduce(&Big::from_be_bytes(secret))?);
    (!k.is_zero()).then_some((params, field, k))
}

/// Our point (04, x, y) for an ECDH key exchange, from our secret: the
/// secret times the curve's base point.
pub fn ecdh_public_key(curve: Curve, secret: &[u8]) -> Option<Vec<u8>> {
    let (params, field, k) = ecdh_scalar(curve, secret)?;
    let g = Point { x: field.from(&params.gx)?, y: field.from(&params.gy)?, z: field.m.one() };
    let (x, y) = field.affine(&field.multiply(&g, &k, 8 * params.size), params.size)?;
    Some([&[4][..], &x, &y].concat())
}

/// The secret an ECDH key exchange shares: the x coordinate of our secret
/// times the server's point. `None` if its point isn't on the curve.
pub fn ecdh_shared_secret(curve: Curve, secret: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    let (params, field, k) = ecdh_scalar(curve, secret)?;
    let q = field.point(&params, theirs)?;
    field.affine(&field.multiply(&q, &k, 8 * params.size), params.size).map(|(x, _)| x)
}

fn vec_zero(limbs: usize) -> Vec<u64> {
    alloc::vec![0; limbs]
}

/// Takes a DER signature (a SEQUENCE of two INTEGERs) apart into r and s.
pub fn split_der(signature: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut outer = Reader::new(signature);
    let mut sequence = outer.sequence()?;
    let r = sequence.unsigned()?;
    let s = sequence.unsigned()?;
    (sequence.is_empty() && outer.is_empty()).then_some((r, s))
}

/// Whether (r, s) signs a message whose hash is `hash`, for the public key
/// `point` (04, then x, then y).
pub fn verify(curve: Curve, point: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
    let params = curve.parameters();
    let size = params.size;
    let (Some(field), Some(order)) = (Modulus::new(&params.p), Modulus::new(&params.n)) else { return false };
    let field = Field { m: field };
    let (r, s) = (Big::from_be_bytes(r), Big::from_be_bytes(s));
    if r.is_zero() || s.is_zero() || r >= params.n || s >= params.n {
        return false;
    }
    // The public key must be on the curve.
    let Some(q) = field.point(&params, point) else { return false };
    let m = &field.m;

    // e: the hash's leftmost bits, as many as n has.
    let e = Big::from_be_bytes(&hash[..hash.len().min(size)]);
    let Some(e) = order.reduce(&e) else { return false };
    let w = order.inverse(&order.to_montgomery(&order.reduce(&s).unwrap()));
    let u1 = Big(order.from_montgomery(&order.mul(&order.to_montgomery(&e), &w)));
    let u2 = Big(order.from_montgomery(&order.mul(&order.to_montgomery(&order.reduce(&r).unwrap()), &w)));

    // u1·G + u2·Q, both at once (Shamir's trick).
    let (Some(gx), Some(gy)) = (field.from(&params.gx), field.from(&params.gy)) else { return false };
    let g = Point { x: gx, y: gy, z: m.one() };
    let gq = field.add(&g, &q);
    let mut sum = Point { x: vec_zero(m.limbs()), y: vec_zero(m.limbs()), z: vec_zero(m.limbs()) };
    for i in (0..u1.bits().max(u2.bits())).rev() {
        sum = field.double(&sum);
        match (u1.bit(i), u2.bit(i)) {
            (true, true) => sum = field.add(&sum, &gq),
            (true, false) => sum = field.add(&sum, &g),
            (false, true) => sum = field.add(&sum, &q),
            (false, false) => {}
        }
    }
    // Its x coordinate, mod n, must be r.
    let Some((x, _)) = field.affine(&sum, size) else { return false };
    order.reduce(&Big::from_be_bytes(&x)).is_some_and(|x| Big(x) == r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;
    use crate::sha2::Hash;
    use crate::testdata::*;

    #[test]
    fn signatures_from_windows() {
        for (curve, hash, point, signature) in [(Curve::P256, Hash::Sha256, P256_POINT, P256_SHA256), (Curve::P384, Hash::Sha384, P384_POINT, P384_SHA384)] {
            let (point, signature) = (hex(point), hex(signature));
            let (r, s) = signature.split_at(curve.size());
            let digest = hash.digest(MESSAGE);
            assert!(verify(curve, &point, &digest, r, s), "{curve:?}");
            let mut other = digest.clone();
            other[0] ^= 1;
            assert!(!verify(curve, &point, &other, r, s), "{curve:?} with another message");
            assert!(!verify(curve, &point, &digest, s, r), "{curve:?} with r and s swapped");
        }
    }

    #[test]
    fn key_exchanges_match_openssl() {
        for (curve, secret, theirs, ours, shared) in
            [(Curve::P256, ECDH_SECRET, ECDH_THEIRS, ECDH_OURS, ECDH_SHARED), (Curve::P384, ECDH384_SECRET, ECDH384_THEIRS, ECDH384_OURS, ECDH384_SHARED)]
        {
            let (secret, theirs) = (hex(secret), hex(theirs));
            assert_eq!(ecdh_public_key(curve, &secret).unwrap(), hex(ours), "{curve:?}");
            assert_eq!(ecdh_shared_secret(curve, &secret, &theirs).unwrap(), hex(shared), "{curve:?}");
            // A point off the curve, or of the wrong shape, is refused.
            let mut off = theirs.clone();
            off[curve.size()] ^= 1;
            assert!(ecdh_shared_secret(curve, &secret, &off).is_none(), "{curve:?}");
            assert!(ecdh_shared_secret(curve, &secret, &theirs[..1 + curve.size()]).is_none(), "{curve:?}");
            assert!(ecdh_public_key(curve, &vec![0; curve.size()]).is_none(), "{curve:?}");
            assert!(ecdh_public_key(curve, &secret[1..]).is_none(), "{curve:?}");
        }
    }
}
