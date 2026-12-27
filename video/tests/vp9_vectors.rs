//! Decodes libvpx's official VP9 conformance vectors and checks every shown
//! frame's MD5 against the one libvpx publishes.
//!
//! The vectors aren't in the repository. Fetch them (with their .md5 files)
//! from https://storage.googleapis.com/downloads.webmproject.org/test_data/libvpx/
//! into %LOCALAPPDATA%\genesis-os\vp9\vectors, or point VP9_VECTORS at them.
//! VP9_FILTER limits the run to names containing it. Without the vectors the
//! test says so and passes.
//!
//!   cargo test -p genesis-video --release --test vp9_vectors -- --nocapture

use genesis_video::{ivf::Ivf, md5, vp9, webm::WebM};
use std::path::{Path, PathBuf};

fn vectors_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("VP9_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/vp9/vectors"),
    };
    dir.is_dir().then_some(dir)
}

/// The packets of a .webm or .ivf file.
fn packets(data: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    if data.starts_with(b"DKIF") {
        return Ok(Ivf::new(data)?.map(|f| f.data.to_vec()).collect());
    }
    let mut w = WebM::new(data)?;
    let track = w.video_track().ok_or("no video track")?.number;
    let mut out = Vec::new();
    while let Some(p) = w.next_packet() {
        if p.track == track {
            out.push(p.data.to_vec());
        }
    }
    Ok(out)
}


/// Checks one vector, decoded with the plain code on one thread and then
/// with AVX2 and tile columns on threads; Err describes the first mismatch.
fn check(path: &Path) -> Result<usize, String> {
    // Plain code on one thread, then AVX2 (where there is) and threads.
    let n = check_with(path, false, false)?;
    check_with(path, true, true).map_err(|e| format!("with AVX2 and threads: {e}"))?;
    Ok(n)
}

fn check_with(path: &Path, threads: bool, simd: bool) -> Result<usize, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let md5_path = PathBuf::from(format!("{}.md5", path.display()));
    let expected: Vec<String> = std::fs::read_to_string(&md5_path)
        .map_err(|e| format!("{}: {e}", md5_path.display()))?
        .lines()
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    let mut dec = vp9::Decoder::new();
    dec.set_simd(simd);
    if threads {
        dec.set_pool(std::sync::Arc::new(genesis_video::pool::StdPool::new(threads_wanted())));
    }
    let mut n = 0;
    for (i, packet) in packets(&data)?.iter().enumerate() {
        let frame = match dec.decode(packet) {
            Ok(f) => f,
            // vp90-2-15-fuzz-flicker is damaged on purpose (it isn't in
            // libvpx's own test list): its MD5s stop where the damage
            // starts, and decoding may fail from there.
            Err(_) if n == expected.len() && path.to_string_lossy().contains("fuzz") => break,
            Err(e) => return Err(format!("packet {i}: {e}")),
        };
        if let Some(f) = frame {
            let got = md5::hex(&f.md5());
            match expected.get(n) {
                Some(want) if *want == got => {}
                Some(want) => {
                    return Err(format!("frame {n} (packet {i}, {}x{}): md5 {got}, expected {want}", f.width, f.height));
                }
                None => return Err(format!("more frames than the md5 file lists ({})", expected.len())),
            }
            n += 1;
        }
    }
    if n != expected.len() {
        return Err(format!("decoded {n} frames, the md5 file lists {}", expected.len()));
    }
    Ok(n)
}

#[test]
fn vp9_conformance_vectors() {
    let Some(dir) = vectors_dir() else {
        eprintln!("VP9 test vectors not found; skipping (see tests/vp9_vectors.rs)");
        return;
    };
    let filter = std::env::var("VP9_FILTER").unwrap_or_default();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            (name.ends_with(".webm") || name.ends_with(".ivf")) && name.contains(&filter)
        })
        .collect();
    files.sort();

    // Several at a time: the vectors are independent.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let queue = std::sync::Mutex::new(files.clone());
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some(path) = queue.lock().unwrap().pop() else { break };
                let r = std::panic::catch_unwind(|| check(&path)).unwrap_or_else(|_| Err("panicked".into()));
                results.lock().unwrap().push((path, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let mut failed = 0;
    let mut frames = 0;
    for (path, r) in &results {
        let name = path.file_name().unwrap().to_string_lossy();
        match r {
            Ok(n) => frames += n,
            Err(e) => {
                failed += 1;
                eprintln!("FAIL {name}: {e}");
            }
        }
    }
    eprintln!("{} of {} vectors match libvpx ({frames} frames)", results.len() - failed, results.len());
    assert_eq!(failed, 0, "{failed} vectors don't match libvpx");
}

/// As many threads as the machine has, but at most 8.
fn threads_wanted() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}
