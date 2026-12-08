//! The root certificates Genesis trusts: the public roots of Microsoft's
//! root program that the PC Genesis was built on had, exported by
//! tools\export-roots.ps1 (their names are in roots\roots.txt).

use alloc::vec::Vec;

use crate::der::Reader;
use crate::x509::Certificate;

static ROOTS: &[u8] = include_bytes!("../roots/roots.der");

/// Every trusted root, read.
pub fn all() -> Vec<Certificate<'static>> {
    let mut reader = Reader::new(ROOTS);
    let mut roots = Vec::new();
    while let Some((_, _, whole)) = reader.next() {
        if let Some(certificate) = Certificate::parse(whole) {
            roots.push(certificate);
        }
    }
    roots
}
