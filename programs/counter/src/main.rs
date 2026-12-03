//! Counts to five, a second at a time. Try `run counter &` to keep using
//! the shell while it runs.

#![no_std]
#![no_main]

use genesis::println;

genesis::entry!(main);

fn main() {
    for i in 1..=5 {
        println!("counter: {i}");
        genesis::sleep(1000);
    }
    println!("counter: done");
}
