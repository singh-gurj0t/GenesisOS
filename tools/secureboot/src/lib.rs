//! Signing Genesis for Secure Boot.
//!
//! Secure Boot starts only EFI programs signed by a key the firmware (or
//! shim, its Microsoft-signed helper) trusts. Genesis signs its bootloader
//! with a key of its own, which the owner of the PC enrolls once in shim's
//! list (MokManager). The bootloader then checks everything it loads (the
//! kernel and the programs) against a list of their hashes signed with the
//! same key, so the chain from the firmware to every program is checked.
//!
//! - [`authenticode_hash`] and [`sign_efi`]: an EFI program's signature, the
//!   way Windows signs programs (Authenticode): a PKCS #7 SignedData over
//!   the program's hash, kept in the program's certificate table.
//! - [`manifest`] and [`sign_manifest`]: the list of files and hashes, and
//!   its signature (RSA, PKCS #1 v1.5 with SHA-256).
//! - [`PrivateKey`]: an RSA key, as OpenSSL writes it (PKCS #8 DER).

use genesis_tls::bignum::{Big, Modulus};
use genesis_tls::der::{self, Reader};
use genesis_tls::rsa::PublicKey;
use genesis_tls::sha2::{Hash, Sha256};
use genesis_tls::x509::{Certificate, Key};

// Object identifiers, as their DER contents.
const SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const RSA_ENCRYPTION: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x03];
const MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x04];
const SPC_INDIRECT_DATA: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x04];
const SPC_PE_IMAGE_DATA: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x01, 0x0F];
/// SHA-256's DigestInfo up to the hash itself (RFC 8017).
const SHA256_DIGEST_INFO: &[u8] = &[0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20];

pub type Result<T> = core::result::Result<T, String>;

// Writing DER.

/// A DER length.
fn length(n: usize) -> Vec<u8> {
    if n < 0x80 {
        return vec![n as u8];
    }
    let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

/// A DER value: tag, length, contents.
pub fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let contents: Vec<u8> = parts.concat();
    let mut out = vec![tag];
    out.extend(length(contents.len()));
    out.extend(contents);
    out
}

fn sequence(parts: &[&[u8]]) -> Vec<u8> {
    tlv(der::SEQUENCE, parts)
}

fn oid(contents: &[u8]) -> Vec<u8> {
    tlv(der::OID, &[contents])
}

fn integer(value: u8) -> Vec<u8> {
    vec![der::INTEGER, 1, value]
}

fn octets(contents: &[u8]) -> Vec<u8> {
    tlv(0x04, &[contents])
}

/// An algorithm with no parameters (a NULL).
fn algorithm(identifier: &[u8]) -> Vec<u8> {
    sequence(&[&oid(identifier), &[0x05, 0x00]])
}

/// A value's contents, without its tag and length.
fn contents(value: &[u8]) -> &[u8] {
    let mut reader = Reader::new(value);
    reader.next().map_or(&[], |(_, contents, _)| contents)
}

// The PE format.

fn u16_at(image: &[u8], at: usize) -> Result<usize> {
    image.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).ok_or_else(|| String::from("that isn't a whole EFI program"))
}

fn u32_at(image: &[u8], at: usize) -> Result<usize> {
    image.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).ok_or_else(|| String::from("that isn't a whole EFI program"))
}

/// Where a PE file's parts are.
struct Layout {
    checksum: usize,
    /// The certificate table's entry in the data directories.
    certificate_entry: usize,
    headers_end: usize,
    /// Each section's raw data: where in the file, and how long.
    sections: Vec<(usize, usize)>,
}

fn layout(image: &[u8]) -> Result<Layout> {
    if image.get(..2) != Some(b"MZ") {
        return Err(String::from("that isn't an EFI program (no MZ header)"));
    }
    let pe = u32_at(image, 0x3C)?;
    if image.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(String::from("that isn't an EFI program (no PE header)"));
    }
    let coff = pe + 4;
    let section_count = u16_at(image, coff + 2)?;
    let optional_size = u16_at(image, coff + 16)?;
    let optional = coff + 20;
    let (directories_count_at, directories) = match u16_at(image, optional)? {
        0x20B => (optional + 108, optional + 112), // PE32+, as 64-bit EFI programs are
        0x10B => (optional + 92, optional + 96),
        _ => return Err(String::from("its optional header is of a kind Genesis doesn't know")),
    };
    if u32_at(image, directories_count_at)? < 5 {
        return Err(String::from("it has no certificate table entry"));
    }
    let headers_end = u32_at(image, optional + 60)?;
    let table = optional + optional_size;
    let sections = (0..section_count)
        .map(|i| {
            let header = table + i * 40;
            Ok((u32_at(image, header + 20)?, u32_at(image, header + 16)?))
        })
        .collect::<Result<Vec<_>>>()?;
    let certificate_entry = directories + 4 * 8;
    if headers_end > image.len() || certificate_entry + 8 > headers_end || sections.iter().any(|&(at, size)| at + size > image.len()) {
        return Err(String::from("its headers and sections don't fit in the file"));
    }
    Ok(Layout { checksum: optional + 64, certificate_entry, headers_end, sections })
}

/// The file's existing certificate table: where, and how big (0 if none).
fn certificate_table(image: &[u8], layout: &Layout) -> Result<(usize, usize)> {
    Ok((u32_at(image, layout.certificate_entry)?, u32_at(image, layout.certificate_entry + 4)?))
}

/// The program's Authenticode hash (SHA-256): everything but the checksum,
/// the certificate table's entry, and the certificate table itself, with
/// the sections in file order.
pub fn authenticode_hash(image: &[u8]) -> Result<[u8; 32]> {
    let layout = layout(image)?;
    let (_, certificates) = certificate_table(image, &layout)?;
    let mut hash = Sha256::new();
    hash.update(&image[..layout.checksum]);
    hash.update(&image[layout.checksum + 4..layout.certificate_entry]);
    hash.update(&image[layout.certificate_entry + 8..layout.headers_end]);
    let mut sections = layout.sections.clone();
    sections.sort_unstable();
    let mut end = layout.headers_end;
    for (at, size) in sections.into_iter().filter(|&(_, size)| size > 0) {
        hash.update(&image[at..at + size]);
        end = end.max(at + size);
    }
    // Anything after the sections, but the certificate table.
    let file_end = image.len().checked_sub(certificates).ok_or("its certificate table is bigger than the file")?;
    if file_end > end {
        hash.update(&image[end..file_end]);
    }
    Ok(hash.finish())
}

/// Authenticode's statement of what's signed: a PE image with this hash.
fn indirect_data(hash: &[u8; 32]) -> Vec<u8> {
    // The image data: no flags, and the file named by the traditional
    // "<<<Obsolete>>>" in UTF-16.
    let obsolete: Vec<u8> = "<<<Obsolete>>>".encode_utf16().flat_map(u16::to_be_bytes).collect();
    let file = tlv(0xA0, &[&tlv(0xA2, &[&tlv(0x80, &[&obsolete])])]);
    let image_data = sequence(&[&[0x03, 0x01, 0x00], &file]);
    let data = sequence(&[&oid(SPC_PE_IMAGE_DATA), &image_data]);
    let digest = sequence(&[&algorithm(SHA256), &octets(hash)]);
    sequence(&[&data, &digest])
}

/// The certificate's issuer and serial number, as DER, which name it in a
/// signature.
fn issuer_and_serial(certificate: &[u8]) -> Result<Vec<u8>> {
    let bad = || String::from("that certificate can't be read");
    let mut outer = Reader::new(certificate).sequence().ok_or_else(bad)?;
    let mut tbs = outer.sequence().ok_or_else(bad)?;
    tbs.optional(0xA0);
    let (_, _, serial) = tbs.next().ok_or_else(bad)?;
    tbs.next().ok_or_else(bad)?; // the signature algorithm
    let (_, _, issuer) = tbs.next().ok_or_else(bad)?;
    Ok(sequence(&[issuer, serial]))
}

/// A PKCS #7 SignedData over `content` (of type `content_type`), with one
/// signer: `key`, whose certificate is `certificate`. The signature covers
/// the content's type and the hash of its contents (without its own tag
/// and length, as Authenticode has it).
fn signed_data(content_type: &[u8], content: &[u8], key: &PrivateKey, certificate: &[u8]) -> Result<Vec<u8>> {
    let digest = Sha256::digest(contents(content));
    let attributes = [
        sequence(&[&oid(CONTENT_TYPE), &tlv(0x31, &[&oid(content_type)])]),
        sequence(&[&oid(MESSAGE_DIGEST), &tlv(0x31, &[&octets(&digest)])]),
    ];
    // DER sorts a SET's members by their encodings.
    let mut sorted: Vec<&[u8]> = attributes.iter().map(Vec::as_slice).collect();
    sorted.sort_unstable();
    let attributes = sorted.concat();
    // The signature is over the attributes as a SET; in the SignerInfo,
    // they're tagged [0] instead.
    let signature = key.sign(&tlv(0x31, &[&attributes]))?;
    let signer = sequence(&[
        &integer(1),
        &issuer_and_serial(certificate)?,
        &algorithm(SHA256),
        &tlv(0xA0, &[&attributes]),
        &algorithm(RSA_ENCRYPTION),
        &octets(&signature),
    ]);
    let signed = sequence(&[
        &integer(1),
        &tlv(0x31, &[&algorithm(SHA256)]),
        &sequence(&[&oid(content_type), &tlv(0xA0, &[content])]),
        &tlv(0xA0, &[certificate]),
        &tlv(0x31, &[&signer]),
    ]);
    Ok(sequence(&[&oid(SIGNED_DATA), &tlv(0xA0, &[&signed])]))
}

/// Signs an (unsigned) EFI program: its Authenticode signature goes in a
/// certificate table appended to it.
pub fn sign_efi(image: &[u8], key: &PrivateKey, certificate: &[u8]) -> Result<Vec<u8>> {
    let layout = layout(image)?;
    if certificate_table(image, &layout)?.1 != 0 {
        return Err(String::from("it's signed already"));
    }
    key.matches(certificate)?;
    // The table starts 8-byte aligned; the padding before it is hashed too.
    let mut image = image.to_vec();
    image.resize(image.len().next_multiple_of(8), 0);
    let hash = authenticode_hash(&image)?;
    let signature = signed_data(SPC_INDIRECT_DATA, &indirect_data(&hash), key, certificate)?;
    // WIN_CERTIFICATE: its length, revision 2.0, PKCS #7 SignedData.
    let at = image.len();
    let length = 8 + signature.len();
    image.extend((length as u32).to_le_bytes());
    image.extend(0x0200u16.to_le_bytes());
    image.extend(0x0002u16.to_le_bytes());
    image.extend(&signature);
    image.resize(image.len().next_multiple_of(8), 0);
    let size = image.len() - at;
    image[layout.certificate_entry..layout.certificate_entry + 4].copy_from_slice(&(at as u32).to_le_bytes());
    image[layout.certificate_entry + 4..layout.certificate_entry + 8].copy_from_slice(&(size as u32).to_le_bytes());
    Ok(image)
}

/// The PKCS #7 signature in a signed EFI program, and the content it signs
/// (the Authenticode statement's contents), for checking with OpenSSL.
pub fn embedded_signature(image: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let layout = layout(image)?;
    let (at, size) = certificate_table(image, &layout)?;
    let table = image.get(at..at + size).filter(|_| size >= 8).ok_or("it isn't signed")?;
    let length = u32::from_le_bytes(table[..4].try_into().unwrap()) as usize;
    let signature = table.get(8..length).ok_or("its certificate table is damaged")?.to_vec();
    // ContentInfo → [0] → SignedData → contentInfo → [0] → the statement.
    let bad = || String::from("its signature can't be read");
    let mut info = Reader::new(&signature).sequence().ok_or_else(bad)?;
    info.expect(der::OID).ok_or_else(bad)?;
    let mut signed = Reader::new(info.expect(0xA0).ok_or_else(bad)?).sequence().ok_or_else(bad)?;
    signed.next().ok_or_else(bad)?;
    signed.next().ok_or_else(bad)?;
    let mut content = signed.sequence().ok_or_else(bad)?;
    content.expect(der::OID).ok_or_else(bad)?;
    let statement = content.expect(0xA0).ok_or_else(bad)?;
    let inner = contents(statement).to_vec();
    if inner.is_empty() {
        return Err(bad());
    }
    let hash = authenticode_hash(image)?;
    if contents(&indirect_data(&hash)) != inner.as_slice() {
        return Err(String::from("the signed hash isn't the program's"));
    }
    Ok((signature, inner))
}

/// An RSA private key.
pub struct PrivateKey {
    n: Vec<u8>,
    e: Vec<u8>,
    d: Vec<u8>,
}

impl PrivateKey {
    /// Reads a key as OpenSSL writes it in DER: PKCS #8 (a PrivateKeyInfo
    /// around the RSA key), or PKCS #1 (the RSA key alone).
    pub fn from_der(der_bytes: &[u8]) -> Result<PrivateKey> {
        let bad = || String::from("that isn't an RSA private key (DER, PKCS #1 or #8)");
        let mut outer = Reader::new(der_bytes).sequence().ok_or_else(bad)?;
        let mut rsa = outer;
        outer.expect(der::INTEGER).ok_or_else(bad)?;
        if let Some(algorithm) = outer.optional(der::SEQUENCE) {
            // PKCS #8: the algorithm, then the RSA key in an OCTET STRING.
            if Reader::new(algorithm).expect(der::OID) != Some(RSA_ENCRYPTION) {
                return Err(bad());
            }
            rsa = Reader::new(outer.expect(0x04).ok_or_else(bad)?).sequence().ok_or_else(bad)?;
        }
        rsa.expect(der::INTEGER).ok_or_else(bad)?;
        let mut next = || rsa.unsigned().map(<[u8]>::to_vec).ok_or_else(bad);
        let (n, e, d) = (next()?, next()?, next()?);
        if Big::from_be_bytes(&n).bits() < 2048 {
            return Err(String::from("that key is shorter than 2048 bits"));
        }
        Ok(PrivateKey { n, e, d })
    }

    /// Signs `message`: RSA, PKCS #1 v1.5, with SHA-256. Checked before
    /// it's returned.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let n = Big::from_be_bytes(&self.n);
        let k = n.bits().div_ceil(8);
        let digest = Sha256::digest(message);
        let mut encoded = vec![0x00, 0x01];
        encoded.resize(k - SHA256_DIGEST_INFO.len() - digest.len() - 1, 0xFF);
        encoded.push(0x00);
        encoded.extend_from_slice(SHA256_DIGEST_INFO);
        encoded.extend_from_slice(&digest);
        let modulus = Modulus::new(&n).ok_or("the key's modulus is even")?;
        let base = modulus.to_montgomery(&modulus.reduce(&Big::from_be_bytes(&encoded)).ok_or("the key is damaged")?);
        let signature = Big(modulus.from_montgomery(&modulus.pow(&base, &Big::from_be_bytes(&self.d)))).to_be_bytes(k);
        if !self.public().verify_pkcs1(Hash::Sha256, message, &signature) {
            return Err(String::from("the key made a signature that doesn't check: it's damaged"));
        }
        Ok(signature)
    }

    pub fn public(&self) -> PublicKey<'_> {
        PublicKey { n: &self.n, e: &self.e }
    }

    /// Checks `certificate` is this key's.
    pub fn matches(&self, certificate: &[u8]) -> Result<()> {
        let certificate = Certificate::parse(certificate).ok_or("that certificate can't be read")?;
        let strip = |b: &[u8]| b.iter().skip_while(|&&x| x == 0).copied().collect::<Vec<u8>>();
        match certificate.key {
            Key::Rsa { n, e } if strip(n) == strip(&self.n) && strip(e) == strip(&self.e) => Ok(()),
            _ => Err(String::from("that certificate isn't this key's")),
        }
    }
}

/// The list of Genesis's files and their SHA-256 hashes, as the bootloader
/// reads it: one "hash path" per line, paths inside the `genesis` folder.
pub fn manifest(files: &[(String, Vec<u8>)]) -> String {
    let mut lines: Vec<String> = files
        .iter()
        .map(|(path, contents)| {
            let hash: String = Sha256::digest(contents).iter().map(|b| format!("{b:02x}")).collect();
            format!("{hash} {path}")
        })
        .collect();
    lines.sort();
    let mut text = String::from("# Genesis's files and their SHA-256 hashes; manifest.sig signs this.\n");
    for line in lines {
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// The manifest's signature: RSA, PKCS #1 v1.5, SHA-256, as raw bytes.
pub fn sign_manifest(text: &str, key: &PrivateKey) -> Result<Vec<u8>> {
    key.sign(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small PE32+ file: headers, a section table with two sections (the
    /// second earlier in the file), and their data.
    fn tiny_pe() -> Vec<u8> {
        let mut image = vec![0u8; 0x600];
        image[..2].copy_from_slice(b"MZ");
        image[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        image[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        image[coff + 2..coff + 4].copy_from_slice(&2u16.to_le_bytes());
        image[coff + 16..coff + 18].copy_from_slice(&240u16.to_le_bytes());
        let optional = coff + 20;
        image[optional..optional + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        image[optional + 60..optional + 64].copy_from_slice(&0x200u32.to_le_bytes());
        image[optional + 108..optional + 112].copy_from_slice(&16u32.to_le_bytes());
        let table = optional + 240;
        for (i, (at, size)) in [(0x400u32, 0x200u32), (0x200, 0x200)].into_iter().enumerate() {
            let header = table + i * 40;
            image[header + 16..header + 20].copy_from_slice(&size.to_le_bytes());
            image[header + 20..header + 24].copy_from_slice(&at.to_le_bytes());
        }
        for (i, byte) in image[0x200..].iter_mut().enumerate() {
            *byte = i as u8;
        }
        image
    }

    #[test]
    fn writes_der_lengths() {
        assert_eq!(length(5), [5]);
        assert_eq!(length(0x80), [0x81, 0x80]);
        assert_eq!(length(0x1234), [0x82, 0x12, 0x34]);
        assert_eq!(tlv(0x04, &[&[1, 2], &[3]]), [0x04, 3, 1, 2, 3]);
    }

    #[test]
    fn the_hash_skips_the_checksum_and_certificate_entry() {
        let image = tiny_pe();
        let hash = authenticode_hash(&image).unwrap();
        let layout = layout(&image).unwrap();
        let mut changed = image.clone();
        changed[layout.checksum] ^= 0xFF;
        assert_eq!(authenticode_hash(&changed).unwrap(), hash);
        // A section's data changes it.
        let mut changed = image.clone();
        changed[0x450] ^= 1;
        assert_ne!(authenticode_hash(&changed).unwrap(), hash);
        // Sections are hashed in file order, whatever order the table has:
        // headers, then 0x200.., then 0x400..
        let mut expected = Sha256::new();
        expected.update(&image[..layout.checksum]);
        expected.update(&image[layout.checksum + 4..layout.certificate_entry]);
        expected.update(&image[layout.certificate_entry + 8..0x200]);
        expected.update(&image[0x200..0x600]);
        assert_eq!(expected.finish(), hash);
    }

    #[test]
    fn refuses_what_isnt_a_program() {
        assert!(authenticode_hash(b"not a program").is_err());
        let mut image = tiny_pe();
        image[0x80] = b'X';
        assert!(authenticode_hash(&image).is_err());
    }

    #[test]
    fn manifests_list_hashes_in_order() {
        let text = manifest(&[(String::from("programs/b.elf"), b"b".to_vec()), (String::from("kernel.elf"), Vec::new())]);
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().any(|l| *l == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 kernel.elf"));
        assert!(lines[0] < lines[1]);
    }
}
