//! Decodes the Argon conformance streams (AOM's formal AV1 conformance
//! suite) and checks each stream's MD5 (over every shown frame of every
//! layer) against the suite's md5_ref.
//!
//! The streams aren't in the repository: dav1d's README points to
//! https://streams.videolan.org/argon/argon.tar.zst (check it against its
//! .sha512sum). Unpack it to %LOCALAPPDATA%\genesis-os\av1\argon (or point
//! ARGON at it). ARGON_DIRS picks directories (default: the profile 0, 1
//! and 2 core and not-Annex-B sets, as dav1d's tests/dav1d_argon.bash
//! does); ARGON_FILTER limits the run to stream names containing it;
//! ARGON_THREADS=n decodes each stream on a pool of n threads; ARGON_PLAIN=1
//! turns the AVX2 code off.
//!
//!   cargo test -p genesis-av1 --release --test argon -- --nocapture

use genesis_av1::{md5::Md5, Decoder};
use std::path::{Path, PathBuf};

fn argon_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("ARGON") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/av1/argon"),
    };
    dir.is_dir().then_some(dir)
}

fn leb128(d: &[u8]) -> Option<(usize, usize)> {
    let mut v = 0u64;
    for i in 0..8 {
        let b = *d.get(i)? as u64;
        v |= (b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some((v as usize, i + 1));
        }
    }
    None
}

/// Whether a file is in Annex B's length-delimited format: a temporal
/// unit, a frame unit, and an OBU that is an empty temporal delimiter.
fn is_annexb(d: &[u8]) -> bool {
    let Some((tu, a)) = leb128(d) else { return false };
    let Some((fu, b)) = leb128(&d[a..]) else { return false };
    if fu + b > tu {
        return false;
    }
    let Some((obu, c)) = leb128(&d[a + b..]) else { return false };
    if obu + c >= fu || obu < 1 {
        return false;
    }
    // (Sizes may be padded leb128s, so the delimiter's length varies.)
    let h = d[a + b + c];
    let obu_type = (h >> 3) & 15;
    obu_type == 2
}

/// A low-overhead (Section 5) stream cut into temporal units at each
/// temporal delimiter.
fn section5_units(d: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut units = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    while pos < d.len() {
        let h = d[pos];
        let obu_type = (h >> 3) & 15;
        let ext = (h >> 2) & 1;
        if (h >> 1) & 1 == 0 {
            return Err("an OBU without a size in a low-overhead stream".into());
        }
        let hl = 1 + ext as usize;
        let (size, n) = leb128(d.get(pos + hl..).ok_or("cut short")?).ok_or("bad OBU size")?;
        if obu_type == 2 && pos > start {
            units.push(&d[start..pos]);
            start = pos;
        }
        pos += hl + n + size;
    }
    if start < d.len() {
        units.push(&d[start..d.len().min(pos)]);
    }
    Ok(units)
}

fn check(stream: &Path, md5_file: &Path) -> Result<usize, String> {
    let data = std::fs::read(stream).map_err(|e| e.to_string())?;
    let want = std::fs::read_to_string(md5_file).map_err(|e| e.to_string())?;
    let want = want.split_whitespace().next().unwrap_or("").to_lowercase();
    let mut dec = Decoder::new();
    dec.set_simd(std::env::var_os("ARGON_PLAIN").is_none());
    if let Some(n) = std::env::var("ARGON_THREADS").ok().and_then(|v| v.parse().ok()) {
        dec.set_pool(std::sync::Arc::new(genesis_av1::pool::StdPool::new(n)));
    }
    let mut m = Md5::new();
    let mut frames = 0;
    if is_annexb(&data) {
        let mut pos = 0;
        while pos < data.len() {
            let (tu, n) = leb128(&data[pos..]).ok_or("bad temporal unit size")?;
            pos += n;
            let unit = data.get(pos..pos + tu).ok_or("temporal unit cut short")?;
            for f in dec.decode_annexb(unit).map_err(|e| format!("temporal unit at {pos}: {e}"))? {
                f.hash(&mut m, false);
                frames += 1;
            }
            pos += tu;
        }
    } else {
        for (i, unit) in section5_units(&data)?.into_iter().enumerate() {
            for f in dec.decode_all(unit).map_err(|e| format!("temporal unit {i}: {e}"))? {
                f.hash(&mut m, false);
                frames += 1;
            }
        }
    }
    let got = genesis_av1::md5::hex(&m.finish());
    if got != want {
        return Err(format!("md5 {got}, expected {want} ({frames} frames)"));
    }
    Ok(frames)
}

#[test]
fn argon_conformance() {
    let Some(dir) = argon_dir() else {
        eprintln!("Argon streams not found; skipping (see tests/argon.rs)");
        return;
    };
    let dirs: Vec<String> = match std::env::var("ARGON_DIRS") {
        Ok(v) => v.split(',').map(str::to_string).collect(),
        Err(_) => [
            "profile0_core",
            "profile0_core_special",
            "profile0_not_annexb",
            "profile0_not_annexb_special",
            "profile1_core",
            "profile1_core_special",
            "profile1_not_annexb",
            "profile1_not_annexb_special",
            "profile2_core",
            "profile2_core_special",
            "profile2_not_annexb",
            "profile2_not_annexb_special",
            "profile_switching",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    };
    let filter = std::env::var("ARGON_FILTER").unwrap_or_default();
    let mut jobs = Vec::new();
    for d in &dirs {
        let streams = dir.join(d).join("streams");
        let Ok(rd) = std::fs::read_dir(&streams) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if name.ends_with(".obu") && name.contains(&filter) {
                let md5 = dir.join(d).join("md5_ref").join(name.replace(".obu", ".md5"));
                jobs.push((format!("{d}/{name}"), p, md5));
            }
        }
    }
    jobs.sort();
    let total = jobs.len();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let queue = std::sync::Mutex::new(jobs);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some((name, p, md5)) = queue.lock().unwrap().pop() else { break };
                let r = std::panic::catch_unwind(|| check(&p, &md5)).unwrap_or_else(|_| Err("panicked".into()));
                results.lock().unwrap().push((name, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let mut failed = 0;
    let mut frames = 0;
    for (name, r) in &results {
        match r {
            Ok(n) => frames += n,
            Err(e) => {
                failed += 1;
                eprintln!("FAIL {name}: {e}");
            }
        }
    }
    eprintln!("{} of {total} Argon streams match ({frames} frames)", total - failed);
    assert_eq!(failed, 0, "{failed} Argon streams don't match");
}
