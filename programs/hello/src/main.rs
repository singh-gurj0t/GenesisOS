//! The first program to run on Genesis OS in user mode.

#![no_std]
#![no_main]

use genesis::{print, println};

genesis::entry!(main);

fn main() {
    let on_stack = 0u8;
    println!("Hello from user mode! I'm a separate program in my own address space.");
    println!(
        "My code is at {:#x} and my stack at {:#x}.",
        main as *const () as usize,
        &on_stack as *const u8 as usize
    );
    println!("The computer has been up for {} ms.", genesis::uptime_ms());
    print!("Press any key: ");
    let key = genesis::read_key();
    println!("you pressed '{}'. Goodbye!", key as char);
}
