//! genesis-sign: signs Genesis for Secure Boot.
//!
//!   genesis-sign efi <key.der> <cert.cer> <in.efi> <out.efi>
//!       Signs an EFI program (the bootloader) with Authenticode.
//!   genesis-sign files <key.der> <genesis-folder>
//!       Writes manifest.txt (the kernel's and programs' SHA-256 hashes) and
//!       manifest.sig (its signature) in the folder.
//!   genesis-sign check <signed.efi> <signature.p7> <content.bin>
//!       Checks a signed program's hash, and writes out its signature and
//!       what it signs, for checking with OpenSSL ("openssl cms -verify").

use std::fs;
use std::path::Path;
use std::process::exit;

use genesis_secureboot::{PrivateKey, embedded_signature, manifest, sign_efi, sign_manifest};

fn read(path: &str) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|e| fail(&format!("can't read {path}: {e}")))
}

fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap_or_else(|e| fail(&format!("can't write {}: {e}", path.display())));
}

fn fail(message: &str) -> ! {
    eprintln!("genesis-sign: {message}");
    exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["efi", key, certificate, input, output] => {
            let key = PrivateKey::from_der(&read(key)).unwrap_or_else(|e| fail(&e));
            let signed = sign_efi(&read(input), &key, &read(certificate)).unwrap_or_else(|e| fail(&format!("{input}: {e}")));
            write(Path::new(output), &signed);
            println!("Signed {input} as {output}");
        }
        ["files", key, folder] => {
            let key = PrivateKey::from_der(&read(key)).unwrap_or_else(|e| fail(&e));
            let folder = Path::new(folder);
            let mut files = vec![(String::from("kernel.elf"), read(&folder.join("kernel.elf").to_string_lossy()))];
            let programs = fs::read_dir(folder.join("programs")).unwrap_or_else(|e| fail(&format!("can't list the programs: {e}")));
            for entry in programs.flatten().filter(|e| e.path().is_file()) {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                files.push((format!("programs/{name}"), read(&entry.path().to_string_lossy())));
            }
            let text = manifest(&files);
            let signature = sign_manifest(&text, &key).unwrap_or_else(|e| fail(&e));
            write(&folder.join("manifest.txt"), text.as_bytes());
            write(&folder.join("manifest.sig"), &signature);
            println!("Signed the hashes of {} files in {}", files.len(), folder.display());
        }
        ["check", signed, signature, content] => {
            let (pkcs7, statement) = embedded_signature(&read(signed)).unwrap_or_else(|e| fail(&format!("{signed}: {e}")));
            write(Path::new(signature), &pkcs7);
            write(Path::new(content), &statement);
            println!("{signed}: its signature is over its hash");
        }
        _ => {
            eprintln!("usage:\n  genesis-sign efi <key.der> <cert.cer> <in.efi> <out.efi>\n  genesis-sign files <key.der> <genesis-folder>\n  genesis-sign check <signed.efi> <signature.p7> <content.bin>");
            exit(2);
        }
    }
}
