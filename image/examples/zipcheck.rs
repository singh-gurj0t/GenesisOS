//! Lists a zip archive with each file's size and the CRC-32 of what
//! genesis-image extracted, and whether its path is safe to unpack, to
//! compare with another tool (Python's zipfile): `cargo run -p
//! genesis-image --example zipcheck -- archive.zip`.

fn main() {
    let path = std::env::args().nth(1).expect("an archive");
    let data = std::fs::read(&path).unwrap();
    let entries = genesis_image::zip::entries(&data, 100_000).unwrap();
    for entry in &entries {
        let safe = genesis_image::zip::safe_path(&entry.name).is_some();
        if entry.is_dir {
            println!("dir {} safe={safe}", entry.name);
            continue;
        }
        match genesis_image::zip::extract(&data, entry, 1 << 30) {
            Ok(contents) => println!("file {} {} {:08x} safe={safe}", entry.name, contents.len(), genesis_image::zip::crc32(&contents)),
            Err(why) => println!("file {} error {why}", entry.name),
        }
    }
}
