//! The hardware-free half of Genesis's driver for Intel's own graphics:
//! Gen12 (Xe-LP), the GPU built into Tiger Lake to Raptor Lake processors,
//! the Victus's Alder Lake-P among them. Registers, sequences and layouts
//! follow Linux's i915 driver (`drivers/gpu/drm/i915`); the code is
//! Genesis's own.
//!
//! - [`ids`]: which chip a PCI ID is, and its graphics and display versions.
//! - [`regs`]: the registers used, and their bits.
//! - [`forcewake`]: keeping the chip's power domains awake while its
//!   registers are used, and which domain each register needs.
//! - [`info`]: stage 1, reading what the chip is (fuses, clocks, power,
//!   what the display shows).
//! - [`sleep`]: the GT's sleep between jobs (RC6), turned on as i915 does.
//! - [`ggtt`], [`ppgtt`]: the chip's global page table, and a context's
//!   own 4-level one.
//! - [`context`], [`commands`]: a copy engine's context image, and the
//!   commands put in its ring.
//! - [`blit`]: stage 2, running a ring on the blitter through execlists and
//!   checking what it drew, with a way out if it doesn't finish.
//! - [`settings`]: the cache settings and workarounds the chip needs before
//!   it runs programs' work.
//! - [`engine`]: running contexts, with batches in them, on the render
//!   engine and the blitter, and resetting an engine that's stuck.
//! - [`display`], [`interrupts`]: what's on the screen and showing another
//!   picture, and the chip's interrupts.
//! - [`screen`]: stage 3, the desktop's picture copied by the blitter and
//!   shown by page flips.
//! - [`panel`], [`vbt`]: what the display lets the computer save while the
//!   screen is lit (only read), and what the firmware says of the panel.
//! - [`node`]: the render node, `/dev/dri/renderD128`: the calls a Linux
//!   program's 3D driver makes, as Linux's i915 answers them.
//! - [`vm`]: a program's own GPU address space, its buffers bound where it
//!   asks (the start of letting programs use the GPU, see
//!   docs/architecture.md).
//! - [`writes`]: every register the driver writes on a real chip, by which
//!   command; no others can be.
//!
//! Everything touches the chip through [`Hardware`], which the kernel
//! implements with the real registers and memory, and the tests with a
//! simulated GPU ([`sim`]), which the kernel has too, for the render node on
//! a computer without the chip.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod blit;
pub mod commands;
pub mod context;
pub mod display;
pub mod engine;
pub mod forcewake;
pub mod ggtt;
pub mod ids;
pub mod info;
pub mod interrupts;
pub mod node;
pub mod panel;
pub mod ppgtt;
pub mod regs;
pub mod screen;
pub mod settings;
pub mod sim;
pub mod sleep;
pub mod vbt;
pub mod vm;
pub mod writes;

/// What the driver needs from the computer.
pub trait Hardware {
    /// Reads the 32-bit register at `offset` in BAR0.
    fn read(&mut self, offset: u32) -> u32;
    /// Writes the 32-bit register at `offset` in BAR0.
    fn write(&mut self, offset: u32, value: u32);
    /// Reads GGTT entry `index` (the second half of BAR0).
    fn read_ggtt(&mut self, index: u32) -> u64;
    /// Writes GGTT entry `index`, as one 64-bit write.
    fn write_ggtt(&mut self, index: u32, entry: u64);
    /// A clock counting microseconds.
    fn micros(&mut self) -> u64;
    /// `pages` 4 KiB pages of memory in a row, zeroed, that the GPU can
    /// read and write; their physical address.
    fn allocate(&mut self, pages: usize) -> Option<u64>;
    /// Gives back `pages` pages from `address`, which [`allocate`] gave.
    ///
    /// [`allocate`]: Hardware::allocate
    fn free(&mut self, address: u64, pages: usize);
    /// Reads 32 bits of memory at physical address `address`.
    fn read_memory(&mut self, address: u64) -> u32;
    /// Writes 32 bits of memory at physical address `address`.
    fn write_memory(&mut self, address: u64, value: u32);
    /// Writes `bytes` from `address` back from the processor's caches to
    /// memory and drops them from the caches (`clflush`), then waits for
    /// that to finish: before the GPU reads what the processor wrote, and
    /// before the processor reads what the GPU wrote.
    fn flush(&mut self, address: u64, bytes: usize);

    /// Waits `micros` microseconds.
    fn delay(&mut self, micros: u64) {
        let until = self.micros() + micros;
        while self.micros() < until {
            core::hint::spin_loop();
        }
    }

    /// The same, where others may well run in the meantime.
    fn rest(&mut self, micros: u64) {
        self.delay(micros);
    }

    /// Waits for the chip to interrupt, for up to `micros` microseconds.
    /// Whether it did; its interrupts are then off, till they're turned on
    /// again (see [`interrupts`]).
    fn wait_interrupt(&mut self, micros: u64) -> bool {
        self.rest(micros);
        false
    }

    /// Whether the GT may sleep when it's left alone, as [`sleep`] set it up
    /// to: then whoever gives it work wakes it first, and tells it to sleep
    /// after.
    fn sleeps(&self) -> bool {
        false
    }

    /// What the last batch did, where the hardware can tell (the simulated
    /// one can).
    fn what_ran(&mut self) -> Option<alloc::string::String> {
        None
    }

    /// Waits until `done` says so, reading register `offset`, for up to
    /// `micros` microseconds. Returns the last value read, and whether it
    /// was done in time.
    fn wait(&mut self, offset: u32, micros: u64, done: impl Fn(u32) -> bool) -> (u32, bool)
    where
        Self: Sized,
    {
        let until = self.micros() + micros;
        loop {
            let value = self.read(offset);
            if done(value) {
                return (value, true);
            }
            if self.micros() >= until {
                return (value, false);
            }
            core::hint::spin_loop();
        }
    }
}
