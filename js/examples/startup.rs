//! How long the engine takes to set up: making the built-in objects and
//! compiling and running prelude.js, then a trivial script. The fastest of
//! many runs counts.
//!
//!   cargo run -p genesis-js --release --example startup

use std::time::Instant;

use genesis_js::Interp;

fn main() {
    let runs = 200;
    let mut best_new = f64::MAX;
    let mut best_run = f64::MAX;
    let mut total_new = 0.0;
    for _ in 0..runs {
        let start = Instant::now();
        let mut interp = Interp::new();
        let made = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        let _ = interp.run("1 + 1");
        let ran = start.elapsed().as_secs_f64() * 1000.0;
        best_new = best_new.min(made);
        best_run = best_run.min(ran);
        total_new += made;
        drop(interp);
    }
    println!("Interp::new   best {best_new:.3} ms, mean {:.3} ms", total_new / runs as f64);
    println!("first script  best {best_run:.3} ms");
}
