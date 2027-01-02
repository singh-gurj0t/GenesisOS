//! WebP decoding checked against Pillow's (libwebp's) decoding of the same
//! files: `testdata/make_webp.py` makes them, each `name.webp` with
//! `name.webp.png` holding what Pillow decoded it to (an animation's frames
//! stacked top to bottom), listed in `testdata/webp/manifest.txt`. Every
//! pixel must match exactly, see-through ones included.

use alloc::format;
use alloc::string::String;

use super::*;

fn folder() -> String {
    format!("{}/testdata/webp/", env!("CARGO_MANIFEST_DIR"))
}

fn read(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}{name}", folder())).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The manifest's lines: (kind, name, durations).
fn manifest() -> Vec<(String, String, Vec<u32>)> {
    let text = String::from_utf8(read("manifest.txt")).unwrap();
    text.lines()
        .map(|line| {
            let mut words = line.split_whitespace();
            let kind = words.next().unwrap().into();
            let name = words.next().unwrap().into();
            let durations = words.next().map_or(Vec::new(), |d| d.split(',').map(|n| n.parse().unwrap()).collect());
            (kind, name, durations)
        })
        .collect()
}

/// Where two pictures' pixels first differ, and how many do.
fn compare(name: &str, got: &[u32], want: &[u32], width: usize) -> Option<String> {
    let differing = got.iter().zip(want).filter(|(a, b)| a != b).count();
    let first = got.iter().zip(want).position(|(a, b)| a != b)?;
    Some(format!("{name}: {differing} pixels differ, the first at ({}, {}): {:08x}, not {:08x}", first % width, first / width, got[first], want[first]))
}

#[test]
fn stills_match_pillow() {
    let mut failures = Vec::new();
    let mut count = 0;
    for (kind, name, _) in manifest() {
        if kind != "still" {
            continue;
        }
        count += 1;
        let reference = crate::decode(&read(&format!("{name}.png"))).unwrap();
        match crate::decode(&read(&name)) {
            Err(e) => failures.push(format!("{name}: {e}")),
            Ok(image) if (image.width, image.height) != (reference.width, reference.height) => {
                failures.push(format!("{name}: {}x{}, not {}x{}", image.width, image.height, reference.width, reference.height))
            }
            Ok(image) => failures.extend(compare(&name, &image.pixels, &reference.pixels, image.width)),
        }
    }
    assert!(count > 50, "only {count} still pictures");
    assert!(failures.is_empty(), "{} of {count} differ:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn animations_match_pillow() {
    let mut failures = Vec::new();
    let mut count = 0;
    for (kind, name, durations) in manifest() {
        if kind != "animation" {
            continue;
        }
        count += 1;
        let file = read(&name);
        let reference = crate::decode(&read(&format!("{name}.png"))).unwrap();
        let mut animation = Animation::new(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(animation.frame_count(), durations.len(), "{name}");
        let size = animation.width * animation.height;
        assert_eq!(reference.pixels.len(), size * durations.len(), "{name}");
        for (i, &duration) in durations.iter().enumerate() {
            let (image, shown) = animation.next_frame().unwrap_or_else(|e| panic!("{name} frame {i}: {e}")).unwrap();
            if shown != duration {
                failures.push(format!("{name} frame {i}: shown for {shown} ms, not {duration}"));
            }
            failures.extend(compare(&format!("{name} frame {i}"), &image.pixels, &reference.pixels[i * size..(i + 1) * size], image.width));
        }
        assert!(animation.next_frame().unwrap().is_none());
        // The first frame is what `decode` gives.
        assert_eq!(crate::decode(&file).unwrap().pixels, reference.pixels[..size], "{name}");
        animation.rewind();
        assert_eq!(animation.next_frame().unwrap().unwrap().0.pixels, reference.pixels[..size], "{name}");
    }
    assert!(count >= 6, "only {count} animations");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn reads_info() {
    let info = |name: &str| super::info(&read(name)).unwrap();
    assert_eq!(info("lossy-61x37.webp"), Info { width: 61, height: 37, animated: false, alpha: false, lossless: false });
    assert_eq!(info("alpha-61x37.webp"), Info { width: 61, height: 37, animated: false, alpha: true, lossless: false });
    assert_eq!(info("lossless-m4.webp"), Info { width: 61, height: 37, animated: false, alpha: true, lossless: true });
    assert!(info("anim-lossless.webp").animated);
}

/// Damaged files (cut short, or with bytes changed) must give an error or
/// a picture, never a crash.
#[test]
fn damaged_files_fail_cleanly() {
    let mut seed = 12345u32;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for (_, name, _) in manifest() {
        let file = read(&name);
        if file.len() > 20_000 {
            continue;
        }
        for cut in (12..file.len()).step_by((file.len() / 24).max(1)) {
            let _ = crate::decode(&file[..cut]);
        }
        for _ in 0..24 {
            let mut damaged = file.clone();
            for _ in 0..1 + random() % 4 {
                let at = 12 + random() as usize % (damaged.len() - 12);
                damaged[at] ^= 1 << (random() % 8);
            }
            if let Ok(mut animation) = Animation::new(&damaged) {
                while let Ok(Some(_)) = animation.next_frame() {}
            } else {
                let _ = crate::decode(&damaged);
            }
        }
    }
}
