//! Runs scripts on the engine, one after another in one global scope, as
//! a page's <script>s run, printing what they log (and any error).
//!
//!   cargo run -p genesis-js --release --example run -- a.js b.js ...

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    // A thread with a program's usual stack (1 MiB), as on Genesis.
    let handle = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let mut interp = genesis_js::Interp::new();
            interp.print = Box::new(|line| println!("{line}"));
            // A real clock, and timers that really wait (as the `js`
            // program does on Genesis).
            interp.clock = Box::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0);
            interp.wait = Box::new(|ms| std::thread::sleep(std::time::Duration::from_secs_f64(ms / 1000.0)));
            interp.max_steps = u64::MAX;
            let start = std::time::Instant::now();
            for file in &files {
                let source = std::fs::read_to_string(file).unwrap();
                if let Err(e) = interp.run_script(&source, file) {
                    let text = interp.describe(&e);
                    println!("error in {file}: {text}");
                    break;
                }
            }
            interp.run_event_loop();
            eprintln!("({:.1} ms)", start.elapsed().as_secs_f64() * 1000.0);
        })
        .unwrap();
    handle.join().unwrap();
}
