//! Decodes libaom's AV1 test vectors and checks every shown frame's MD5
//! against the one libaom publishes.
//!
//! The vectors aren't in the repository. Fetch the ones listed in libaom's
//! test/test_vectors.cc (with their .md5 files) from
//! https://storage.googleapis.com/aom-test-data/ into
//! %LOCALAPPDATA%\genesis-os\av1\vectors (checking them against libaom's
//! test/test-data.sha1), or point AV1_VECTORS at them. AV1_FILTER limits the
//! run to names containing it. Without the vectors the test says so and
//! passes.
//!
//!   cargo test -p genesis-av1 --release --test av1_vectors -- --nocapture

use genesis_av1::Decoder;
use genesis_video::{ivf::Ivf, webm::WebM};
use std::path::{Path, PathBuf};

fn vectors_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("AV1_VECTORS") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("genesis-os/av1/vectors"),
    };
    dir.is_dir().then_some(dir)
}

/// The temporal units of an .ivf, .mkv or .webm file.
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

/// Checks one vector with the plain code and with AVX2 (where the
/// processor has it), each on one thread and on several.
fn check(path: &Path) -> Result<usize, String> {
    let n = check_with(path, false, false)?;
    check_with(path, true, false).map_err(|e| format!("with threads: {e}"))?;
    check_with(path, false, true).map_err(|e| format!("AVX2: {e}"))?;
    check_with(path, true, true).map_err(|e| format!("AVX2 with threads: {e}"))?;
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
    let mut dec = Decoder::new();
    dec.set_simd(simd);
    if threads {
        dec.set_pool(std::sync::Arc::new(genesis_av1::pool::StdPool::new(8)));
    }
    let mut n = 0;
    for (i, packet) in packets(&data)?.iter().enumerate() {
        if i == 0 && !genesis_av1::is_keyframe(packet) {
            return Err("the first packet isn't seen as a key frame".into());
        }
        let frame = dec.decode(packet).map_err(|e| format!("packet {i}: {e}"))?;
        if let Some(f) = frame {
            let got = genesis_av1::md5::hex(&f.md5());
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
fn av1_conformance_vectors() {
    let Some(dir) = vectors_dir() else {
        eprintln!("AV1 test vectors not found; skipping (see tests/av1_vectors.rs)");
        return;
    };
    let filter = std::env::var("AV1_FILTER").unwrap_or_default();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            (name.ends_with(".webm") || name.ends_with(".ivf") || name.ends_with(".mkv")) && name.contains(&filter)
        })
        .collect();
    files.sort();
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
    eprintln!("{} of {} vectors match libaom ({frames} frames)", results.len() - failed, results.len());
    assert_eq!(failed, 0, "{failed} vectors don't match libaom");
}
