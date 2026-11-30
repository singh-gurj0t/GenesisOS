//! Builds the key the bootloader checks Genesis's files with into it: the
//! RSA public key in `secureboot/genesis-secure-boot.cer`, made by
//! `tools/secureboot/make-key.ps1`. Without that file, the bootloader is
//! built to check nothing (and says so).

use std::fs;
use std::path::Path;

use genesis_tls::x509::{Certificate, Key};

fn main() {
    let certificate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../secureboot/genesis-secure-boot.cer");
    println!("cargo:rerun-if-changed={}", certificate.display());
    let key = fs::read(&certificate).ok().map(|der| match Certificate::parse(&der).map(|c| c.key) {
        Some(Key::Rsa { n, e }) => (n.to_vec(), e.to_vec()),
        _ => panic!("{} isn't an RSA certificate Genesis can read", certificate.display()),
    });
    let code = match key {
        Some((n, e)) => format!("pub const SIGNING_KEY: Option<(&[u8], &[u8])> = Some((&{n:?}, &{e:?}));\n"),
        None => String::from("pub const SIGNING_KEY: Option<(&[u8], &[u8])> = None;\n"),
    };
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("signing_key.rs");
    fs::write(out, code).unwrap();
}
