//! JavaScript in the terminal, on Genesis's own engine (the genesis-js
//! crate).
//!
//!   js              a console: type JavaScript, press Enter, see the result
//!   js script.js    runs a script file, printing what it logs

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;

use genesis::{print, println};
use genesis_js::{Interp, Value};

genesis::entry!(main);

const ENTER: u8 = b'\n';
const BACKSPACE: u8 = 0x08;

fn main() {
    let mut interp = Interp::new();
    interp.print = Box::new(|line| println!("{line}"));
    interp.clock = Box::new(|| genesis::clock() as f64 * 1000.0);
    // Timers (setTimeout and friends) really wait.
    interp.wait = Box::new(|ms| genesis::sleep(ms as u64));
    interp.random ^= genesis::uptime_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;

    let path = genesis::args().trim();
    if !path.is_empty() {
        let source = match genesis::read_file(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(problem) => {
                println!("js: can't read {path}: {problem}");
                genesis::exit(1);
            }
        };
        if let Err(problem) = interp.run(&source) {
            println!("{problem}");
            genesis::exit(1);
        }
        return;
    }

    println!("JavaScript, on Genesis's own engine. Type some and press Enter; .exit leaves.");
    loop {
        let line = read_line("> ");
        match line.trim() {
            ".exit" => return,
            "" => continue,
            _ => {}
        }
        match interp.run(&line) {
            Ok(Value::Undefined) => println!("undefined"),
            Ok(value) => {
                let shown = interp.display(&value);
                // Strings show quoted, as in other consoles.
                if let Value::String(_) = value {
                    println!("'{shown}'");
                } else {
                    println!("{shown}");
                }
            }
            Err(problem) => println!("{problem}"),
        }
    }
}

/// A line typed at the prompt (Backspace works).
fn read_line(prompt: &str) -> String {
    let mut line = String::new();
    print!("{prompt}");
    loop {
        match genesis::read_key() {
            0 => genesis::exit(0),
            ENTER => {
                println!();
                return line;
            }
            BACKSPACE => {
                if line.pop().is_some() {
                    // Write the line again over itself, a space longer.
                    print!("\r{prompt}{line} \r{prompt}{line}");
                }
            }
            key if (b' '..=b'~').contains(&key) => {
                line.push(key as char);
                print!("{}", key as char);
            }
            _ => {}
        }
    }
}
