//! The engine's speed on the benchmark set in `js/bench`: each script runs
//! three times, and the fastest run counts.
//!
//!   cargo run -p genesis-js --release --example bench [names...]

use std::time::Instant;

use genesis_js::Interp;

fn main() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bench");
    let wanted: Vec<String> = std::env::args().skip(1).collect();
    // Paths to .js files run those instead of the set.
    let paths: Vec<std::path::PathBuf> = wanted.iter().filter(|w| w.ends_with(".js")).map(std::path::PathBuf::from).collect();
    let wanted: Vec<String> = if paths.is_empty() { wanted } else { Vec::new() };
    let mut files: Vec<_> = if paths.is_empty() { std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "js")).collect() } else { paths };
    files.sort();
    let mut total = 0.0;
    println!("{:<12} {:>10}  result", "benchmark", "ms");
    for path in files {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        if !wanted.is_empty() && !wanted.contains(&name) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let mut best = f64::MAX;
        let mut shown = String::new();
        for _ in 0..3 {
            let mut interp = Interp::new();
            interp.max_steps = u64::MAX;
            let start = Instant::now();
            let result = interp.run(&source);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            best = best.min(ms);
            shown = match result {
                Ok(value) => interp.display(&value),
                Err(error) => format!("error: {error}"),
            };
        }
        total += best;
        println!("{name:<12} {best:>10.1}  {shown}");
    }
    println!("{:<12} {total:>10.1}", "total");
}
