//! Driver for AHCI, the standard interface of SATA disk controllers.
//!
//! A controller has up to 32 ports, one per disk. For each command we fill
//! in a command header and table in memory, describing the ATA command and
//! where its data goes, then set a bit in the port's Command Issue register.
//! The controller does the transfer itself (DMA) and clears the bit when
//! it's done.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::block::{self, BlockDevice, Result, SECTOR_SIZE};
use crate::memory::{self, PAGE_SIZE, phys_to_virt};
use crate::sync::Mutex;
use crate::{interrupts, pci};

// Controller registers.
const CAPABILITIES: u64 = 0x00;
const GLOBAL_CONTROL: u64 = 0x04;
const PORTS_IMPLEMENTED: u64 = 0x0C;
const CAPABILITIES_2: u64 = 0x24;
const HANDOFF: u64 = 0x28;
const CAN_ADDRESS_64_BIT: u32 = 1 << 31;
const AHCI_ENABLE: u32 = 1 << 31;
const SUPPORTS_HANDOFF: u32 = 1 << 0;
const FIRMWARE_OWNED: u32 = 1 << 0;
const OS_OWNED: u32 = 1 << 1;
const FIRMWARE_BUSY: u32 = 1 << 4;
const PORT_REGISTERS: u64 = 0x100;
const PORT_REGISTERS_SIZE: u64 = 0x80;

// Port registers.
const COMMAND_LIST_BASE: u64 = 0x00;
const FIS_BASE: u64 = 0x08;
const INTERRUPT_STATUS: u64 = 0x10;
const COMMAND: u64 = 0x18;
const TASK_FILE: u64 = 0x20;
const SIGNATURE: u64 = 0x24;
const SATA_STATUS: u64 = 0x28;
const SATA_ERROR: u64 = 0x30;
const COMMAND_ISSUE: u64 = 0x38;
const START: u32 = 1 << 0;
const FIS_RECEIVE: u32 = 1 << 4;
const FIS_RECEIVE_RUNNING: u32 = 1 << 14;
const LIST_RUNNING: u32 = 1 << 15;
const BUSY: u32 = 1 << 7;
const DATA_REQUEST: u32 = 1 << 3;
const ERROR: u32 = 1 << 0;
const TASK_FILE_ERROR: u32 = 1 << 30;
const SATA_DISK: u32 = 0x0000_0101;
const DEVICE_PRESENT: u32 = 3;
const INTERFACE_ACTIVE: u32 = 1;

// ATA commands.
const IDENTIFY: u8 = 0xEC;
const READ_DMA_EXT: u8 = 0x25;
const WRITE_DMA_EXT: u8 = 0x35;
const FLUSH_CACHE_EXT: u8 = 0xEA;
const HOST_TO_DEVICE_FIS: u8 = 0x27;
const LBA_MODE: u8 = 1 << 6;

// Where things go in each port's page of memory.
const COMMAND_LIST: u64 = 0; // 32 command headers; we only use the first
const RECEIVED_FIS: u64 = 1024;
const COMMAND_TABLE: u64 = 2048; // the command, then one data region entry
const DATA_REGION_ENTRY: u64 = COMMAND_TABLE + 0x80;

/// Pages in each port's buffer, which one command reads into or writes
/// from: 256 KiB. Each command costs the same however much it moves (and
/// a lot in a virtual machine, where every register access traps), so
/// big files read 64 times faster than a page at a time.
const BUFFER_PAGES: u64 = 64;

/// A SATA disk on an AHCI port.
pub struct Disk {
    port: Mutex<Port>,
    sectors: u64,
    pub model: String,
}

struct Port {
    /// Virtual address of the port's registers.
    registers: u64,
    /// Physical address of its command list, received FIS and command table.
    memory: u64,
    /// Physical address of the pages the disk reads into and writes from,
    /// and how many there are (one, if a run of them couldn't be had).
    buffer: u64,
    buffer_pages: u64,
}

/// How long a command may take: a drive writing out its cache may need
/// seconds (Linux waits as long).
const COMMAND_MS: u64 = 30_000;

/// Waits until `done()` or `milliseconds` pass. Commands finish quickly, so
/// polling is good enough for now.
fn wait(milliseconds: u64, done: impl Fn() -> bool) -> bool {
    let deadline = interrupts::ticks() + (milliseconds * interrupts::TIMER_HZ).div_ceil(1000) + 1;
    while !done() {
        if interrupts::ticks() > deadline {
            // (This core may not have run for a while, in a virtual machine.)
            return done();
        }
        core::hint::spin_loop();
    }
    true
}

fn read_register(address: u64) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn write_register(address: u64, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// Sets up an AHCI controller and returns the disks attached to it.
pub fn init(controller: &pci::Device) -> Vec<Arc<Disk>> {
    let Some(registers) = controller.bar(5) else {
        return Vec::new();
    };
    controller.enable_memory_and_dma();
    let size = PORT_REGISTERS + 32 * PORT_REGISTERS_SIZE;
    let Some(base) = memory::map_device_memory(registers, size) else {
        return Vec::new();
    };

    // The firmware may still be using the controller; ask for it politely.
    if read_register(base + CAPABILITIES_2) & SUPPORTS_HANDOFF != 0 {
        write_register(base + HANDOFF, read_register(base + HANDOFF) | OS_OWNED);
        wait(50, || read_register(base + HANDOFF) & (FIRMWARE_OWNED | FIRMWARE_BUSY) == 0);
    }
    write_register(base + GLOBAL_CONTROL, read_register(base + GLOBAL_CONTROL) | AHCI_ENABLE);

    let addresses_below_4gib = read_register(base + CAPABILITIES) & CAN_ADDRESS_64_BIT == 0;
    let implemented = read_register(base + PORTS_IMPLEMENTED);
    (0..32)
        .filter(|port| implemented & (1 << port) != 0)
        .filter_map(|port| Disk::open(base + PORT_REGISTERS + port * PORT_REGISTERS_SIZE, addresses_below_4gib))
        .map(Arc::new)
        .collect()
}

impl Port {
    fn read(&self, register: u64) -> u32 {
        read_register(self.registers + register)
    }

    fn write(&self, register: u64, value: u32) {
        write_register(self.registers + register, value)
    }

    fn stop(&self) -> Result<()> {
        self.write(COMMAND, self.read(COMMAND) & !(START | FIS_RECEIVE));
        let stopped = wait(500, || self.read(COMMAND) & (LIST_RUNNING | FIS_RECEIVE_RUNNING) == 0);
        if stopped { Ok(()) } else { Err("the disk port won't stop") }
    }

    fn start(&self) {
        wait(500, || self.read(COMMAND) & LIST_RUNNING == 0);
        self.write(COMMAND, self.read(COMMAND) | FIS_RECEIVE);
        self.write(COMMAND, self.read(COMMAND) | START);
    }

    /// Runs one ATA command moving `sectors` sectors between sector `lba`
    /// and the port's buffer, and waits for it to finish.
    fn command(&self, command: u8, lba: u64, sectors: usize, write: bool) -> Result<()> {
        if !wait(1000, || self.read(TASK_FILE) & (BUSY | DATA_REQUEST) == 0) {
            return Err("the disk is stuck busy");
        }
        let memory = phys_to_virt(self.memory);
        unsafe {
            // Command header: command length (5 dwords), direction, and how
            // many data region entries (one, unless there's no data).
            let header = (memory + COMMAND_LIST) as *mut u32;
            let regions = (sectors > 0) as u32;
            header.write_volatile(5 | (write as u32) << 6 | regions << 16);
            header.add(1).write_volatile(0);

            let table = (memory + COMMAND_TABLE) as *mut u8;
            table.write_bytes(0, 0x80 + 16);
            let fis = [
                HOST_TO_DEVICE_FIS,
                0x80, // this FIS carries a command
                command,
                0,
                lba as u8,
                (lba >> 8) as u8,
                (lba >> 16) as u8,
                LBA_MODE,
                (lba >> 24) as u8,
                (lba >> 32) as u8,
                (lba >> 40) as u8,
                0,
                sectors as u8,
                (sectors >> 8) as u8,
            ];
            core::ptr::copy_nonoverlapping(fis.as_ptr(), table, fis.len());

            let entry = (memory + DATA_REGION_ENTRY) as *mut u32;
            entry.write_volatile(self.buffer as u32);
            entry.add(1).write_volatile((self.buffer >> 32) as u32);
            entry.add(3).write_volatile((sectors.max(1) * SECTOR_SIZE - 1) as u32);
        }

        self.write(INTERRUPT_STATUS, u32::MAX);
        self.write(COMMAND_ISSUE, 1);
        let finished = wait(COMMAND_MS, || {
            self.read(COMMAND_ISSUE) & 1 == 0 || self.read(INTERRUPT_STATUS) & TASK_FILE_ERROR != 0
        });
        if !finished {
            return Err("the disk didn't respond");
        }
        if self.read(INTERRUPT_STATUS) & TASK_FILE_ERROR != 0 || self.read(TASK_FILE) & ERROR != 0 {
            return Err("the disk reported an error");
        }
        Ok(())
    }

    fn buffer(&self) -> *mut u8 {
        phys_to_virt(self.buffer) as *mut u8
    }
}

impl Disk {
    /// Sets up the port at `registers` if a SATA disk is plugged into it.
    fn open(registers: u64, addresses_below_4gib: bool) -> Option<Disk> {
        let status = read_register(registers + SATA_STATUS);
        if status & 0xF != DEVICE_PRESENT || (status >> 8) & 0xF != INTERFACE_ACTIVE {
            return None;
        }
        if read_register(registers + SIGNATURE) != SATA_DISK {
            return None; // a CD drive or something else
        }
        let memory = memory::allocate_zeroed_frame()?;
        // A run of pages the controller can reach; failing that, one.
        let run = memory::allocate_contiguous(BUFFER_PAGES).filter(|&run| {
            let reachable = !addresses_below_4gib || (run + BUFFER_PAGES * PAGE_SIZE - 1) >> 32 == 0;
            if !reachable {
                memory::free_contiguous(run, BUFFER_PAGES);
            }
            reachable
        });
        let (buffer, buffer_pages) = match run {
            Some(run) => (run, BUFFER_PAGES),
            None => match memory::allocate_zeroed_frame() {
                Some(page) => (page, 1),
                None => {
                    memory::free_frame(memory);
                    return None;
                }
            },
        };
        let port = Port { registers, memory, buffer, buffer_pages };
        if addresses_below_4gib && (memory | buffer) >> 32 != 0 || port.stop().is_err() {
            memory::free_frame(memory);
            memory::free_contiguous(buffer, buffer_pages);
            return None;
        }

        port.write(COMMAND_LIST_BASE, (memory + COMMAND_LIST) as u32);
        port.write(COMMAND_LIST_BASE + 4, ((memory + COMMAND_LIST) >> 32) as u32);
        port.write(FIS_BASE, (memory + RECEIVED_FIS) as u32);
        port.write(FIS_BASE + 4, ((memory + RECEIVED_FIS) >> 32) as u32);
        let table = memory + COMMAND_TABLE;
        unsafe {
            let header = (phys_to_virt(memory) + COMMAND_LIST) as *mut u32;
            header.add(2).write_volatile(table as u32);
            header.add(3).write_volatile((table >> 32) as u32);
        }
        port.write(SATA_ERROR, u32::MAX); // writing ones clears old errors
        port.write(INTERRUPT_STATUS, u32::MAX);
        port.start();

        port.command(IDENTIFY, 0, 1, false).ok()?;
        let identity = unsafe { core::slice::from_raw_parts(port.buffer() as *const u16, 256) };
        let lba48 = identity[100..104].iter().rev().fold(0, |sum, &w| sum << 16 | w as u64);
        let lba28 = (identity[61] as u64) << 16 | identity[60] as u64;
        let sectors = if lba48 != 0 { lba48 } else { lba28 };
        // The model name is ASCII with each pair of characters swapped.
        let model: String = identity[27..47]
            .iter()
            .flat_map(|w| [(w >> 8) as u8 as char, *w as u8 as char])
            .collect();
        Some(Disk { port: Mutex::new(port), sectors, model: String::from(model.trim()) })
    }
}

impl BlockDevice for Disk {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        let port = self.port.lock();
        let sectors_per_command = port.buffer_pages as usize * PAGE_SIZE as usize / SECTOR_SIZE;
        for (i, chunk) in buffer.chunks_mut(sectors_per_command * SECTOR_SIZE).enumerate() {
            let at = lba + (i * sectors_per_command) as u64;
            port.command(READ_DMA_EXT, at, chunk.len() / SECTOR_SIZE, false)?;
            unsafe { core::ptr::copy_nonoverlapping(port.buffer(), chunk.as_mut_ptr(), chunk.len()) };
        }
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        let port = self.port.lock();
        let sectors_per_command = port.buffer_pages as usize * PAGE_SIZE as usize / SECTOR_SIZE;
        for (i, chunk) in buffer.chunks(sectors_per_command * SECTOR_SIZE).enumerate() {
            let at = lba + (i * sectors_per_command) as u64;
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), port.buffer(), chunk.len()) };
            port.command(WRITE_DMA_EXT, at, chunk.len() / SECTOR_SIZE, true)?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.port.lock().command(FLUSH_CACHE_EXT, 0, 0, false)
    }
}
