//! Prints the bytecode a script compiles to.
//!
//!   cargo run -p genesis-js --example dump -- file.js

fn main() {
    let path = std::env::args().nth(1).expect("a .js file");
    let source = std::fs::read_to_string(path).unwrap();
    let mut interp = genesis_js::Interp::new();
    match interp.compile_script(&source, "", genesis_js::parser::Goal::Script) {
        Ok(code) => print!("{}", code.dump()),
        Err(e) => println!("{}", interp.describe(&e)),
    }
}
