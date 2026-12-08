//! X.509 certificates (RFC 5280): reading them, and checking a server's
//! chain of them. The server's own certificate must name the host and be in
//! date; each certificate must be signed by the next (an authority's), up
//! to one signed by a root Genesis trusts.
//!
//! Not checked yet: revocation (OCSP and CRLs), name constraints, and
//! policy extensions.

use alloc::string::String;
use alloc::vec::Vec;

use crate::der::{self, Reader};
use crate::ecdsa::{self, Curve};
use crate::rsa;
use crate::sha2::Hash;

/// How a certificate is signed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algorithm {
    RsaPkcs1(Hash),
    Ecdsa(Hash),
    /// Anything else (SHA-1 on old roots, say), which can't sign for us.
    Other,
}

/// A public key.
#[derive(Clone, Copy, Debug)]
pub enum Key<'a> {
    Rsa { n: &'a [u8], e: &'a [u8] },
    Ec { curve: Curve, point: &'a [u8] },
    Other,
}

impl Key<'_> {
    /// Whether `signature` signs `message` with this key.
    pub fn verifies(&self, algorithm: Algorithm, message: &[u8], signature: &[u8]) -> bool {
        match (*self, algorithm) {
            (Key::Rsa { n, e }, Algorithm::RsaPkcs1(hash)) => rsa::PublicKey { n, e }.verify_pkcs1(hash, message, signature),
            (Key::Ec { curve, point }, Algorithm::Ecdsa(hash)) => {
                ecdsa::split_der(signature).is_some_and(|(r, s)| ecdsa::verify(curve, point, &hash.digest(message), r, s))
            }
            _ => false,
        }
    }
}

/// A certificate, pointing into its DER.
#[derive(Clone, Debug)]
pub struct Certificate<'a> {
    /// The part that's signed.
    pub signed: &'a [u8],
    pub algorithm: Algorithm,
    pub signature: &'a [u8],
    /// Names, as their DER (compared byte for byte).
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    /// When it's valid, as YYYYMMDDhhmmss.
    pub not_before: u64,
    pub not_after: u64,
    pub key: Key<'a>,
    /// The host names it's for (its subject alternative names), and any
    /// IP addresses.
    pub names: Vec<&'a str>,
    pub addresses: Vec<&'a [u8]>,
    /// Whether it may sign other certificates.
    pub authority: bool,
    /// How many authorities may come below it, if it says.
    pub path_length: Option<usize>,
    /// Whether its key may sign certificates, if it says (key usage).
    pub signs_certificates: Option<bool>,
    /// Whether it may be used for websites: true unless it lists purposes
    /// (extended key usage) and that isn't one.
    pub for_servers: bool,
}

// Object identifiers, as their DER contents.
const SHA256_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B];
const SHA384_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0C];
const SHA512_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0D];
const ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
const ECDSA_SHA384: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x03];
const ECDSA_SHA512: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x04];
const RSA_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const EC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x2B, 0x81, 0x04, 0x00, 0x22];
const ALTERNATIVE_NAMES: &[u8] = &[0x55, 0x1D, 0x11];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];
const KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F];
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x25];
/// Extended key usages: websites (server authentication), and anything.
const SERVER_AUTH: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
const ANY_PURPOSE: &[u8] = &[0x55, 0x1D, 0x25, 0x00];
/// The most names (and addresses) a certificate may list.
const MAX_NAMES: usize = 1000;

fn algorithm(identifier: &[u8]) -> Algorithm {
    let oid = Reader::new(identifier).expect(der::OID).unwrap_or(&[]);
    match oid {
        SHA256_RSA => Algorithm::RsaPkcs1(Hash::Sha256),
        SHA384_RSA => Algorithm::RsaPkcs1(Hash::Sha384),
        SHA512_RSA => Algorithm::RsaPkcs1(Hash::Sha512),
        ECDSA_SHA256 => Algorithm::Ecdsa(Hash::Sha256),
        ECDSA_SHA384 => Algorithm::Ecdsa(Hash::Sha384),
        ECDSA_SHA512 => Algorithm::Ecdsa(Hash::Sha512),
        _ => Algorithm::Other,
    }
}

/// UTCTime (YYMMDDhhmmssZ) or GeneralizedTime (YYYYMMDDhhmmssZ) as a
/// number YYYYMMDDhhmmss.
fn time(reader: &mut Reader) -> Option<u64> {
    let (tag, text, _) = reader.next()?;
    let digits = text.strip_suffix(b"Z")?;
    // (The length first: a long run of digits would overflow the number.)
    if !matches!(digits.len(), 12 | 14) || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = digits.iter().fold(0u64, |n, &d| n * 10 + (d - b'0') as u64);
    match (tag, digits.len()) {
        // Two-digit years: 50 to 99 are the 1900s.
        (der::UTC_TIME, 12) => Some(number + if number / 10_000_000_000 >= 50 { 19 } else { 20 } * 1_000_000_000_000),
        (der::GENERALIZED_TIME, 14) => Some(number),
        _ => None,
    }
}

impl<'a> Certificate<'a> {
    pub fn parse(bytes: &'a [u8]) -> Option<Certificate<'a>> {
        let mut outer = Reader::new(bytes).sequence()?;
        let (_, tbs, signed) = outer.next()?;
        let algorithm = algorithm(outer.expect(der::SEQUENCE)?);
        let signature = outer.bits()?;

        let mut tbs = Reader::new(tbs);
        tbs.optional(0xA0); // version
        tbs.expect(der::INTEGER)?; // serial number
        tbs.expect(der::SEQUENCE)?; // the signature algorithm again
        let (_, _, issuer) = tbs.next()?;
        let mut validity = tbs.sequence()?;
        let (not_before, not_after) = (time(&mut validity)?, time(&mut validity)?);
        let (_, _, subject) = tbs.next()?;

        let mut key_info = tbs.sequence()?;
        let mut key_algorithm = key_info.sequence()?;
        let key_bits = key_info.bits()?;
        let key = match key_algorithm.expect(der::OID)? {
            RSA_KEY => {
                let mut rsa = Reader::new(key_bits).sequence()?;
                Key::Rsa { n: rsa.unsigned()?, e: rsa.unsigned()? }
            }
            EC_KEY => match key_algorithm.expect(der::OID)? {
                P256 => Key::Ec { curve: Curve::P256, point: key_bits },
                P384 => Key::Ec { curve: Curve::P384, point: key_bits },
                _ => Key::Other,
            },
            _ => Key::Other,
        };

        let mut certificate =
            Certificate {
                signed,
                algorithm,
                signature,
                issuer,
                subject,
                not_before,
                not_after,
                key,
                names: Vec::new(),
                addresses: Vec::new(),
                authority: false,
                path_length: None,
                signs_certificates: None,
                for_servers: true,
            };
        tbs.optional(0x81);
        tbs.optional(0x82);
        if let Some(extensions) = tbs.optional(0xA3) {
            let mut list = Reader::new(extensions).sequence()?;
            while !list.is_empty() {
                let mut extension = list.sequence()?;
                let id = extension.expect(der::OID)?;
                let critical = extension.optional(der::BOOLEAN) == Some(&[0xFF]);
                let value = extension.expect(der::OCTET_STRING)?;
                match id {
                    ALTERNATIVE_NAMES => {
                        let mut names = Reader::new(value).sequence()?;
                        while let Some((tag, name, _)) = names.next() {
                            // (Real certificates name at most a few hundred.)
                            if certificate.names.len() + certificate.addresses.len() >= MAX_NAMES {
                                return None;
                            }
                            // dNSName, [2] IMPLICIT IA5String.
                            match tag {
                                0x82 if name.len() <= 253 => certificate.names.push(core::str::from_utf8(name).ok()?),
                                // iPAddress, [7] IMPLICIT OCTET STRING.
                                0x87 => certificate.addresses.push(name),
                                _ => {}
                            }
                        }
                    }
                    BASIC_CONSTRAINTS => {
                        let mut constraints = Reader::new(value).sequence()?;
                        certificate.authority = constraints.optional(der::BOOLEAN) == Some(&[0xFF]);
                        // How many authorities may come below this one.
                        if let Some(limit) = constraints.optional(der::INTEGER) {
                            certificate.path_length = Some(match limit {
                                [n] => *n as usize,
                                _ => usize::MAX,
                            });
                        }
                    }
                    KEY_USAGE => {
                        // A BIT STRING (its first byte counts unused bits at
                        // the end): bit 5 is "may sign certificates".
                        let bits = Reader::new(value).expect(der::BIT_STRING)?;
                        certificate.signs_certificates = Some(bits.get(1).is_some_and(|&b| b & 0x04 != 0));
                    }
                    EXTENDED_KEY_USAGE => {
                        let mut purposes = Reader::new(value).sequence()?;
                        let mut for_servers = false;
                        while let Some((_, purpose, _)) = purposes.next() {
                            for_servers |= purpose == SERVER_AUTH || purpose == ANY_PURPOSE;
                        }
                        certificate.for_servers = for_servers;
                    }
                    // A restriction Genesis doesn't understand (name
                    // constraints, say) that must be obeyed: refuse the
                    // certificate rather than ignore it.
                    _ if critical => return None,
                    _ => {}
                }
            }
        }
        Some(certificate)
    }

    /// Whether it's for `host` (a wildcard covers one label), or the IPv4
    /// address `host` spells.
    pub fn names_host(&self, host: &str) -> bool {
        let octets: Vec<u8> = host.split('.').filter_map(|part| part.parse().ok()).collect();
        if octets.len() == 4 && host.split('.').count() == 4 {
            return self.addresses.contains(&&octets[..]);
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.names.iter().any(|name| {
            let name = name.to_ascii_lowercase();
            match name.strip_prefix("*.") {
                Some(domain) => host.split_once('.').is_some_and(|(label, rest)| !label.is_empty() && rest == domain && domain.contains('.')),
                None => name == host,
            }
        })
    }

    pub fn valid_at(&self, now: u64) -> bool {
        self.not_before <= now && now <= self.not_after
    }

    /// Whether `issuer` signed this certificate.
    pub fn issued_by(&self, issuer: &Certificate) -> bool {
        self.issuer == issuer.subject && issuer.key.verifies(self.algorithm, self.signed, self.signature)
    }
}

/// Why a server's certificates weren't accepted.
pub fn verify_chain(chain: &[Vec<u8>], host: &str, now: u64) -> Result<(), String> {
    let certificates: Vec<Certificate> = chain.iter().map(|c| Certificate::parse(c)).collect::<Option<_>>().ok_or("one of its certificates couldn't be read")?;
    let leaf = certificates.first().ok_or("it sent no certificate")?;
    if certificates.len() > 10 {
        return Err(String::from("it sent far too many certificates"));
    }
    if !leaf.names_host(host) {
        // (Shortened, and only printable: they come from the server.)
        let printable = |name: &&str| name.chars().filter(|c| c.is_ascii_graphic()).take(64).collect::<String>();
        let names = leaf.names.iter().take(4).map(printable).collect::<Vec<_>>().join(", ");
        return Err(alloc::format!("its certificate is for {names}, not {host}"));
    }
    if !leaf.for_servers {
        return Err(String::from("its certificate isn't meant for websites"));
    }
    if !leaf.valid_at(now) {
        return Err(String::from(if now > leaf.not_after { "its certificate has expired (or this PC's clock is wrong)" } else { "its certificate isn't valid yet (or this PC's clock is wrong)" }));
    }
    const UNTRUSTED: &str = "its certificate isn't from an authority Genesis trusts";
    let roots = crate::roots::all();
    let mut current = leaf;
    for below in 0..8 {
        if roots.iter().any(|root| current.issued_by(root)) {
            return Ok(());
        }
        // A self-signed certificate is a root, and not one of ours.
        if current.issuer == current.subject {
            return Err(String::from(UNTRUSTED));
        }
        // The authority above: one that may sign certificates for websites,
        // with no more authorities below it than it allows.
        let allowed = |c: &&Certificate| {
            c.authority
                && c.valid_at(now)
                && c.for_servers
                && c.signs_certificates != Some(false)
                && c.path_length.is_none_or(|limit| below <= limit)
        };
        current = certificates[1..].iter().filter(allowed).find(|c| current.issued_by(c)).ok_or(UNTRUSTED)?;
    }
    Err(String::from("its chain of certificates is too long"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_roots_and_checks_their_own_signatures() {
        let roots = crate::roots::all();
        assert!(roots.len() >= 20, "only {} roots", roots.len());
        let mut checked = 0;
        // (Old version 1 roots have no extensions, so don't say they're
        // authorities; as roots, they needn't.)
        assert!(roots.iter().filter(|r| r.authority).count() >= roots.len() - 4);
        for root in &roots {
            assert_eq!(root.issuer, root.subject, "a root that isn't self-signed");
            if root.algorithm != Algorithm::Other {
                assert!(root.issued_by(root), "a root whose own signature doesn't check out: {root:?}");
                checked += 1;
            }
        }
        // Most are signed with SHA-256 or better (some old ones with SHA-1).
        assert!(checked >= roots.len() / 2, "only {checked} checked");
        // Some RSA and some P-256 and P-384 ones among them.
        assert!(roots.iter().any(|r| matches!(r.key, Key::Ec { curve: Curve::P384, .. })));
        assert!(roots.iter().any(|r| matches!(r.key, Key::Rsa { .. })));
    }

    #[test]
    fn checks_an_intermediate_against_its_root() {
        let intermediate = Certificate::parse(include_bytes!("testdata/intermediate.der")).unwrap();
        assert!(intermediate.authority);
        assert_eq!(intermediate.algorithm, Algorithm::RsaPkcs1(Hash::Sha384));
        let roots = crate::roots::all();
        let issuer = roots.iter().find(|r| r.subject == intermediate.issuer).expect("its root");
        assert!(intermediate.issued_by(issuer));
        // A different root didn't sign it.
        assert!(roots.iter().filter(|r| r.subject != intermediate.issuer).all(|r| !intermediate.issued_by(r)));
    }

    #[test]
    fn matches_host_names() {
        let mut certificate = Certificate::parse(include_bytes!("testdata/intermediate.der")).unwrap();
        certificate.names = alloc::vec!["example.com", "*.example.org"];
        assert!(certificate.names_host("example.com"));
        assert!(certificate.names_host("EXAMPLE.com."));
        assert!(certificate.names_host("www.example.org"));
        assert!(!certificate.names_host("example.org"));
        assert!(!certificate.names_host("a.b.example.org"));
        assert!(!certificate.names_host("www.example.com"));
    }

    #[test]
    fn checks_a_real_chain() {
        // example.com's: its own (P-256), Cloudflare's, and SSL.com's, up to
        // SSL.com's root.
        let chain = alloc::vec![
            include_bytes!("testdata/example-0.der").to_vec(),
            include_bytes!("testdata/example-1.der").to_vec(),
            include_bytes!("testdata/example-2.der").to_vec(),
        ];
        let now = 20261129120000;
        assert_eq!(verify_chain(&chain, "example.com", now), Ok(()));
        assert_eq!(verify_chain(&chain, "www.example.com", now), Ok(()));
        assert!(verify_chain(&chain, "example.org", now).unwrap_err().contains("not example.org"));
        assert!(verify_chain(&chain, "example.com", 21000101000000).unwrap_err().contains("expired"));
        // Without its intermediates it doesn't reach a root.
        assert!(verify_chain(&chain[..1], "example.com", now).unwrap_err().contains("authority"));
        // Nor with its signature changed.
        let mut forged = chain.clone();
        let at = forged[0].len() - 6;
        forged[0][at] ^= 1;
        assert!(verify_chain(&forged, "example.com", now).unwrap_err().contains("authority"));
    }

    #[test]
    fn reads_times() {
        let utc = [0x17, 13, b'2', b'6', b'1', b'1', b'2', b'9', b'1', b'2', b'0', b'0', b'0', b'0', b'Z'];
        assert_eq!(time(&mut Reader::new(&utc)), Some(20261129120000));
        let old = [0x17, 13, b'9', b'9', b'0', b'1', b'0', b'1', b'0', b'0', b'0', b'0', b'0', b'0', b'Z'];
        assert_eq!(time(&mut Reader::new(&old)), Some(19990101000000));
    }
}
