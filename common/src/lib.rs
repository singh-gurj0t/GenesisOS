//! Code shared by the bootloader and the kernel.

#![no_std]

pub mod boot_info;
pub mod elf;
pub mod layout;
pub mod paging;
