//! Misbehaves on purpose: tries to read the kernel's memory. The kernel
//! should stop this program and carry on as if nothing happened.

#![no_std]
#![no_main]

use genesis::println;

genesis::entry!(main);

fn main() {
    println!("crash: trying to read the kernel's memory...");
    let kernel = 0xFFFF_FFFF_8000_0000 as *const u64;
    let stolen = unsafe { kernel.read_volatile() };
    println!("crash: read {stolen:#x}. This line should never appear!");
}
