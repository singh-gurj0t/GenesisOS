//! Each CPU core's Global Descriptor Table (GDT) and Task State Segment (TSS).
//!
//! In 64-bit mode segments barely matter, but every core still needs a GDT
//! for the kernel and user code segments, and a TSS of its own to find two
//! stacks: the kernel stack to use when an interrupt arrives in user mode,
//! and the emergency stack it switches to on a double fault, so that even a
//! kernel stack overflow ends on the crash screen.

use alloc::boxed::Box;
use core::arch::asm;
use core::mem::size_of;
use core::sync::atomic::Ordering::Relaxed;

use crate::cpu::{self, DescriptorTablePointer};
use crate::smp;

pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
// Ring 3 (user mode) selectors. `syscall`/`sysret` need the order kernel
// code, kernel data, user data, user code.
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;

/// Interrupt Stack Table slot used for double faults (slots are numbered from 1).
pub const DOUBLE_FAULT_IST: u8 = 1;

const EMERGENCY_STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
struct TaskStateSegment {
    reserved0: u32,
    privilege_stacks: [u64; 3],
    reserved1: u64,
    interrupt_stacks: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    io_map_base: u16,
}

/// One core's GDT, TSS and emergency stack.
#[repr(C, align(16))]
pub struct CpuTables {
    gdt: [u64; 7],
    tss: TaskStateSegment,
    emergency_stack: [u8; EMERGENCY_STACK_SIZE],
}

impl CpuTables {
    const fn new() -> CpuTables {
        CpuTables {
            gdt: [
                0,
                0x00AF_9A00_0000_FFFF, // kernel code: present, ring 0, executable, 64-bit
                0x00CF_9200_0000_FFFF, // kernel data: present, ring 0, writable
                0x00CF_F200_0000_FFFF, // user data: present, ring 3, writable
                0x00AF_FA00_0000_FFFF, // user code: present, ring 3, executable, 64-bit
                0,                     // TSS descriptor (16 bytes), filled in by `load`
                0,
            ],
            tss: TaskStateSegment {
                reserved0: 0,
                privilege_stacks: [0; 3],
                reserved1: 0,
                interrupt_stacks: [0; 7],
                reserved2: 0,
                reserved3: 0,
                // No I/O permission bitmap: point past the end of the TSS.
                io_map_base: size_of::<TaskStateSegment>() as u16,
            },
            emergency_stack: [0; EMERGENCY_STACK_SIZE],
        }
    }
}

static mut BOOT_CPU_TABLES: CpuTables = CpuTables::new();

/// Replaces the firmware's GDT with the boot core's. Call once, before
/// `interrupts::init`.
pub fn init() -> *mut CpuTables {
    let tables = &raw mut BOOT_CPU_TABLES;
    unsafe { load(tables) };
    tables
}

/// Creates and loads the tables for another core, on that core.
pub fn init_ap() -> *mut CpuTables {
    let tables = Box::into_raw(Box::new(CpuTables::new()));
    unsafe { load(tables) };
    tables
}

unsafe fn load(tables: *mut CpuTables) {
    unsafe {
        let stack_top = (&raw const (*tables).emergency_stack) as u64 + EMERGENCY_STACK_SIZE as u64;
        let mut interrupt_stacks = [0; 7];
        interrupt_stacks[DOUBLE_FAULT_IST as usize - 1] = stack_top;
        (*tables).tss.interrupt_stacks = interrupt_stacks;

        let tss = (&raw const (*tables).tss) as u64;
        let limit = (size_of::<TaskStateSegment>() - 1) as u64;
        let tss_entry = TSS_SELECTOR as usize / 8;
        (*tables).gdt[tss_entry] = (limit & 0xFFFF)
            | ((tss & 0xFF_FFFF) << 16)
            | (0x89 << 40) // present, 64-bit TSS
            | (((limit >> 16) & 0xF) << 48)
            | (((tss >> 24) & 0xFF) << 56);
        (*tables).gdt[tss_entry + 1] = tss >> 32;

        cpu::load_gdt(&DescriptorTablePointer {
            limit: (size_of::<[u64; 7]>() - 1) as u16,
            base: (&raw const (*tables).gdt) as u64,
        });

        // CS can only be reloaded with a far jump or return; then reload the
        // data segments and the task register.
        asm!(
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            "mov ss, {data:x}",
            "mov fs, {null:x}",
            "mov gs, {null:x}",
            "ltr {tss:x}",
            code = in(reg) KERNEL_CODE as u64,
            data = in(reg) KERNEL_DATA,
            null = in(reg) 0u16,
            tss = in(reg) TSS_SELECTOR,
            tmp = out(reg) _,
        );
    }
}

/// Sets the stack this core switches to when an interrupt arrives while a
/// program is running in user mode.
pub fn set_kernel_stack(top: u64) {
    let tables = smp::current().tables.load(Relaxed);
    unsafe { (*tables).tss.privilege_stacks = [top, 0, 0] };
}
