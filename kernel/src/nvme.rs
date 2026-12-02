//! NVMe: the fast SSDs in today's laptops (and QEMU's `nvme` device).
//!
//! The controller takes commands through submission queues in memory and
//! answers through completion queues, each with a "doorbell" register to
//! say how far we've got. We set up the admin queues, ask the controller
//! about itself and its first namespace (the drive's storage), make one
//! I/O queue pair, then read and write a page at a time through a buffer,
//! polling for each answer.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

use spin::Mutex;

use crate::block::{self, BlockDevice, Result, SECTOR_SIZE};
use crate::{interrupts, memory, pci};

const CAP: u64 = 0x00;
const CC: u64 = 0x14;
const CSTS: u64 = 0x1C;
const AQA: u64 = 0x24;
const ASQ: u64 = 0x28;
const ACQ: u64 = 0x30;
const DOORBELLS: u64 = 0x1000;

const ADMIN_CREATE_SQ: u8 = 0x01;
const ADMIN_CREATE_CQ: u8 = 0x05;
const ADMIN_IDENTIFY: u8 = 0x06;
const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;

/// Entries in each queue (each fits a page: 64-byte submissions, 16-byte
/// completions).
const ENTRIES: u16 = 64;
const PAGE: usize = 4096;

/// One submission queue and the completion queue it answers on.
struct Queue {
    id: u16,
    submissions: u64,
    completions: u64,
    tail: u16,
    head: u16,
    /// Flips each time round the completion queue, so new answers stand out.
    phase: bool,
    next_command: u16,
}

struct Controller {
    base: u64,
    stride: u64,
    admin: Queue,
    io: Queue,
    /// A page for data on its way to or from the drive.
    buffer: u64,
}

pub struct Nvme {
    pub model: String,
    /// The namespace's size in its own blocks, and how big those are.
    blocks: u64,
    block_size: usize,
    controller: Mutex<Controller>,
}

fn read32(address: u64) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn write32(address: u64, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}
fn read64(address: u64) -> u64 {
    unsafe { (address as *const u64).read_volatile() }
}
fn write64(address: u64, value: u64) {
    unsafe { (address as *mut u64).write_volatile(value) }
}

fn wait(ms: u64, done: impl Fn() -> bool) -> bool {
    let until = interrupts::ticks() + ms * interrupts::TIMER_HZ / 1000 + 1;
    while interrupts::ticks() < until {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

/// Whether `device` is an NVMe controller.
pub fn is_nvme(device: &pci::Device) -> bool {
    (device.class, device.subclass, device.interface) == (0x01, 0x08, 0x02)
}

impl Queue {
    fn new(id: u16) -> Option<Queue> {
        Some(Queue {
            id,
            submissions: memory::allocate_zeroed_frame()?,
            completions: memory::allocate_zeroed_frame()?,
            tail: 0,
            head: 0,
            phase: true,
            next_command: 0,
        })
    }
}

impl Controller {
    /// Sends `command` (its 16 dwords, with the opcode in the first) on
    /// queue `io` or the admin queue, and waits for its answer. Returns
    /// the completion's first dword.
    fn submit(&mut self, io: bool, mut command: [u32; 16]) -> Result<u32> {
        let (base, stride) = (self.base, self.stride);
        let queue = if io { &mut self.io } else { &mut self.admin };
        queue.next_command = queue.next_command.wrapping_add(1);
        command[0] |= (queue.next_command as u32) << 16;
        let slot = memory::phys_to_virt(queue.submissions) + queue.tail as u64 * 64;
        for (i, &dword) in command.iter().enumerate() {
            write32(slot + i as u64 * 4, dword);
        }
        queue.tail = (queue.tail + 1) % ENTRIES;
        fence(Ordering::SeqCst);
        write32(base + DOORBELLS + (2 * queue.id as u64) * stride, queue.tail as u32);

        let entry = memory::phys_to_virt(queue.completions) + queue.head as u64 * 16;
        let phase = queue.phase;
        if !wait(5000, || (read32(entry + 12) >> 16) & 1 == phase as u32) {
            return Err("the NVMe drive didn't answer");
        }
        let (result, status) = (read32(entry), read32(entry + 12) >> 17);
        queue.head = (queue.head + 1) % ENTRIES;
        if queue.head == 0 {
            queue.phase = !queue.phase;
        }
        write32(base + DOORBELLS + (2 * queue.id as u64 + 1) * stride, queue.head as u32);
        if status & 0x7FF != 0 {
            return Err("the NVMe drive reported an error");
        }
        Ok(result)
    }

    /// Reads (or writes) `count` blocks at block `first`, through the buffer.
    fn transfer(&mut self, write: bool, first: u64, count: u32) -> Result<()> {
        let mut command = [0u32; 16];
        command[0] = if write { IO_WRITE } else { IO_READ } as u32;
        command[1] = 1; // namespace 1
        command[6] = self.buffer as u32;
        command[7] = (self.buffer >> 32) as u32;
        command[10] = first as u32;
        command[11] = (first >> 32) as u32;
        command[12] = count - 1;
        self.submit(true, command).map(|_| ())
    }
}

impl Nvme {
    pub fn init(device: &pci::Device) -> Option<Nvme> {
        let registers = device.bar(0)?;
        device.enable_memory_and_dma();
        let base = memory::map_device_memory(registers, 0x2000)?;
        let capabilities = read64(base + CAP);
        let stride = 4u64 << ((capabilities >> 32) & 0xF);
        let timeout = ((capabilities >> 24) & 0xFF).max(1) * 500;

        // Turn it off, set up the admin queues, turn it on.
        write32(base + CC, read32(base + CC) & !1);
        if !wait(timeout, || read32(base + CSTS) & 1 == 0) {
            return None;
        }
        let admin = Queue::new(0)?;
        let entries = (ENTRIES - 1) as u32;
        write32(base + AQA, entries << 16 | entries);
        write64(base + ASQ, admin.submissions);
        write64(base + ACQ, admin.completions);
        // NVM commands, 4 KiB pages, 64-byte submissions, 16-byte completions.
        write32(base + CC, 6 << 16 | 4 << 20 | 1);
        if !wait(timeout, || read32(base + CSTS) & 3 == 1) {
            return None;
        }

        let mut controller = Controller { base, stride, admin, io: Queue::new(1)?, buffer: memory::allocate_zeroed_frame()? };
        let buffer = memory::phys_to_virt(controller.buffer) as *const u8;
        let identify = |controller: &mut Controller, namespace: u32, kind: u32| {
            let mut command = [0u32; 16];
            command[0] = ADMIN_IDENTIFY as u32;
            command[1] = namespace;
            command[6] = controller.buffer as u32;
            command[7] = (controller.buffer >> 32) as u32;
            command[10] = kind;
            controller.submit(false, command)
        };
        identify(&mut controller, 0, 1).ok()?;
        let model = {
            let bytes = unsafe { core::slice::from_raw_parts(buffer.add(24), 40) };
            String::from(core::str::from_utf8(bytes).unwrap_or("NVMe drive").trim())
        };
        identify(&mut controller, 1, 0).ok()?;
        let info = unsafe { core::slice::from_raw_parts(buffer, PAGE) };
        let blocks = u64::from_le_bytes(info[0..8].try_into().unwrap());
        let format = (info[26] & 0xF) as usize;
        let block_shift = info[128 + format * 4 + 2];
        let block_size = 1usize << block_shift;
        if blocks == 0 || !(512..=PAGE).contains(&block_size) {
            return None;
        }

        // One I/O queue pair: completions first, then the submissions.
        let (io_completions, io_submissions) = (controller.io.completions, controller.io.submissions);
        let mut command = [0u32; 16];
        command[0] = ADMIN_CREATE_CQ as u32;
        command[6] = io_completions as u32;
        command[7] = (io_completions >> 32) as u32;
        command[10] = entries << 16 | 1;
        command[11] = 1; // physically contiguous, no interrupts
        controller.submit(false, command).ok()?;
        let mut command = [0u32; 16];
        command[0] = ADMIN_CREATE_SQ as u32;
        command[6] = io_submissions as u32;
        command[7] = (io_submissions >> 32) as u32;
        command[10] = entries << 16 | 1;
        command[11] = 1 << 16 | 1; // answers on completion queue 1; contiguous
        controller.submit(false, command).ok()?;

        Some(Nvme { model, blocks, block_size, controller: Mutex::new(controller) })
    }
}

impl BlockDevice for Nvme {
    fn sectors(&self) -> u64 {
        self.blocks * (self.block_size / SECTOR_SIZE) as u64
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<()> {
        block::check_range(lba, buffer.len(), self.sectors())?;
        let mut controller = self.controller.lock();
        let page = memory::phys_to_virt(controller.buffer) as *const u8;
        let per_block = self.block_size / SECTOR_SIZE;
        let mut done = 0;
        while done < buffer.len() {
            // A page's worth of the drive's blocks, from the one holding
            // the next sector we want.
            let sector = lba + (done / SECTOR_SIZE) as u64;
            let first_block = sector / per_block as u64;
            let skip = (sector % per_block as u64) as usize * SECTOR_SIZE;
            let count = ((PAGE / self.block_size) as u64).min(self.blocks - first_block) as u32;
            controller.transfer(false, first_block, count)?;
            let available = count as usize * self.block_size - skip;
            let take = available.min(buffer.len() - done);
            unsafe { core::ptr::copy_nonoverlapping(page.add(skip), buffer[done..].as_mut_ptr(), take) };
            done += take;
        }
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<()> {
        block::check_range(lba, buffer.len(), self.sectors())?;
        let mut controller = self.controller.lock();
        let page = memory::phys_to_virt(controller.buffer) as *mut u8;
        let per_block = self.block_size / SECTOR_SIZE;
        let mut done = 0;
        while done < buffer.len() {
            let sector = lba + (done / SECTOR_SIZE) as u64;
            let first_block = sector / per_block as u64;
            let skip = (sector % per_block as u64) as usize * SECTOR_SIZE;
            let count = ((PAGE / self.block_size) as u64).min(self.blocks - first_block) as u32;
            let span = count as usize * self.block_size;
            let take = (span - skip).min(buffer.len() - done);
            // Blocks only partly overwritten are read first, to keep the rest.
            if skip != 0 || take < span {
                controller.transfer(false, first_block, count)?;
            }
            unsafe { core::ptr::copy_nonoverlapping(buffer[done..].as_ptr(), page.add(skip), take) };
            controller.transfer(true, first_block, count)?;
            done += take;
        }
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        let mut command = [0u32; 16];
        command[0] = IO_FLUSH as u32;
        command[1] = 1;
        self.controller.lock().submit(true, command).map(|_| ())
    }
}

/// Sets up every NVMe drive among `devices`.
pub fn init_all(devices: &[pci::Device]) -> Vec<Arc<Nvme>> {
    devices.iter().filter(|d| is_nvme(d)).filter_map(Nvme::init).map(Arc::new).collect()
}