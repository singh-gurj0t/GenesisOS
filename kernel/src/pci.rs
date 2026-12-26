//! PCI, the bus most devices sit on, disk controllers included. Every
//! device has a small configuration space that says what it is and where
//! its registers are; we read it through the legacy I/O ports 0xCF8/0xCFC.

use alloc::vec::Vec;

use crate::cpu::{inl, outl};
use crate::sync::Mutex;

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

const COMMAND: u8 = 0x04;
const COMMAND_MEMORY: u32 = 1 << 1;
const COMMAND_BUS_MASTER: u32 = 1 << 2;
/// No interrupts by the old wires (INTx).
const COMMAND_NO_WIRE: u32 = 1 << 10;
const BAR0: u8 = 0x10;
const CAPABILITIES: u8 = 0x34;
/// In the status register (the top half of COMMAND's dword): there's a
/// list of capabilities.
const STATUS_CAPABILITIES: u32 = 1 << 4;
const CAPABILITY_POWER: u8 = 0x01;
/// Interrupts by messages (MSI), and what its first register says.
const CAPABILITY_MSI: u8 = 0x05;
const MSI_ENABLE: u32 = 1 << 16;
/// How many messages it may send (their number's logarithm).
const MSI_SEVERAL: u32 = 7 << 20;
const MSI_64_BIT: u32 = 1 << 23;
const MSI_CAN_MASK: u32 = 1 << 24;
const CAPABILITY_EXPRESS: u8 = 0x10;
const BAR_64_BIT: u32 = 0b100;

/// One function of one device on the bus.
#[derive(Clone, Copy)]
pub struct Device {
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub interface: u8,
}

/// Configuration space accesses go through one shared address register.
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn config_address(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    1 << 31 | (bus as u32) << 16 | (slot as u32) << 11 | (function as u32) << 8 | (offset as u32 & 0xFC)
}

fn read(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
    let _lock = CONFIG_LOCK.lock();
    unsafe {
        outl(CONFIG_ADDRESS, config_address(bus, slot, function, offset));
        inl(CONFIG_DATA)
    }
}

fn write(bus: u8, slot: u8, function: u8, offset: u8, value: u32) {
    let _lock = CONFIG_LOCK.lock();
    unsafe {
        outl(CONFIG_ADDRESS, config_address(bus, slot, function, offset));
        outl(CONFIG_DATA, value);
    }
}

/// Reads `width` bytes (1, 2 or 4) of any function's configuration space,
/// for the firmware's AML. Only the first 256 bytes are reachable this way.
pub fn config_read(bus: u8, slot: u8, function: u8, offset: u16, width: u8) -> Option<u32> {
    if offset as usize + width as usize > 256 || slot > 31 || function > 7 {
        return None;
    }
    let dword = read(bus, slot, function, offset as u8);
    let shift = (offset % 4) * 8;
    Some(match width {
        1 => (dword >> shift) & 0xFF,
        2 if offset % 2 == 0 => (dword >> shift) & 0xFFFF,
        4 if offset % 4 == 0 => dword,
        _ => return None,
    })
}

pub fn config_write(bus: u8, slot: u8, function: u8, offset: u16, width: u8, value: u32) -> Option<()> {
    if offset as usize + width as usize > 256 || slot > 31 || function > 7 {
        return None;
    }
    let shift = (offset % 4) * 8;
    let mask: u32 = match width {
        1 => 0xFF,
        2 if offset % 2 == 0 => 0xFFFF,
        4 if offset % 4 == 0 => u32::MAX,
        _ => return None,
    };
    let _lock = CONFIG_LOCK.lock();
    unsafe {
        outl(CONFIG_ADDRESS, config_address(bus, slot, function, offset as u8));
        let old = if width == 4 { 0 } else { inl(CONFIG_DATA) };
        outl(CONFIG_DATA, (old & !(mask << shift)) | (value & mask) << shift);
    }
    Some(())
}

/// How a device was set to interrupt, before [`Device::interrupt_by_message`]:
/// registers of its configuration, and what they said.
pub struct Interrupting(Vec<(u8, u32)>);

impl Device {
    pub fn read(&self, offset: u8) -> u32 {
        read(self.bus, self.slot, self.function, offset)
    }

    pub fn write(&self, offset: u8, value: u32) {
        write(self.bus, self.slot, self.function, offset, value)
    }

    /// The physical address of memory-mapped register block (BAR) `index`.
    pub fn bar(&self, index: u8) -> Option<u64> {
        let offset = BAR0 + 4 * index;
        let low = self.read(offset);
        if low & 1 != 0 {
            return None; // an I/O port range, not memory
        }
        let high = if low & BAR_64_BIT != 0 { self.read(offset + 4) as u64 } else { 0 };
        Some(high << 32 | (low & !0xF) as u64)
    }

    /// Where its capability `id` is in its configuration space (0x01 power
    /// management, 0x05 MSI, 0x10 PCI Express), if it has one.
    pub fn capability(&self, id: u8) -> Option<u8> {
        if (self.read(COMMAND) >> 16) & STATUS_CAPABILITIES == 0 {
            return None;
        }
        let mut at = (self.read(CAPABILITIES) & 0xFC) as u8;
        for _ in 0..48 {
            if at == 0 {
                return None;
            }
            let header = self.read(at);
            if header & 0xFF == id as u32 {
                return Some(at);
            }
            at = ((header >> 8) & 0xFC) as u8;
        }
        None
    }

    /// Has the device interrupt by a message (MSI): writing `data` to
    /// `address`, which is how it reaches a processor (see
    /// `apic::message_address`). `None` if it can't. The other way back is
    /// [`Device::interrupt_as_before`].
    pub fn interrupt_by_message(&self, address: u32, data: u16) -> Option<Interrupting> {
        let at = self.capability(CAPABILITY_MSI)?;
        let control = self.read(at);
        let wide = control & MSI_64_BIT != 0;
        let data_at = at + if wide { 12 } else { 8 };
        // (The status in the command register's upper half clears where
        // ones are written: none are.)
        let mut before = Vec::from([(at, control), (at + 4, self.read(at + 4)), (data_at, self.read(data_at)), (COMMAND, self.read(COMMAND) & 0xFFFF)]);
        let off = control & !(MSI_ENABLE | MSI_SEVERAL);
        self.write(at, off);
        self.write(at + 4, address);
        if wide {
            before.push((at + 8, self.read(at + 8)));
            self.write(at + 8, 0);
        }
        self.write(data_at, data as u32);
        if control & MSI_CAN_MASK != 0 {
            before.push((data_at + 4, self.read(data_at + 4)));
            self.write(data_at + 4, 0);
        }
        self.write(COMMAND, self.read(COMMAND) & 0xFFFF | COMMAND_NO_WIRE);
        self.write(at, off | MSI_ENABLE);
        Some(Interrupting(before))
    }

    /// Puts back how the device interrupted `before`.
    pub fn interrupt_as_before(&self, before: &Interrupting) {
        let (at, control) = before.0[0];
        // (Off while the rest changes, then as it was.)
        self.write(at, self.read(at) & !MSI_ENABLE);
        before.0[1..].iter().for_each(|&(register, was)| self.write(register, was));
        self.write(at, control);
    }

    /// What the device's power-management registers say: its power state
    /// (0 is full power, 3 asleep), if it has them.
    pub fn power_state(&self) -> Option<u32> {
        Some(self.read(self.capability(CAPABILITY_POWER)? + 4) & 3)
    }

    /// Puts the device into D3hot (asleep, still powered) through its power
    /// management registers, as Linux's `pci_set_low_power_state` does, and
    /// waits the 10 ms the spec gives it. `Err` if it has no such registers
    /// or doesn't say it's in D3 after 100 ms.
    pub fn to_d3hot(&self) -> Result<(), &'static str> {
        let at = self.capability(CAPABILITY_POWER).ok_or("it has no power management registers")?;
        let control = self.read(at + 4);
        // Leave the "PME status" bit alone: writing it clears it.
        self.write(at + 4, (control & !0x8003) | 3);
        for _ in 0..10 {
            crate::scheduler::sleep(10);
            if self.read(at + 4) & 3 == 3 {
                return Ok(());
            }
        }
        Err("it didn't say it was in D3 within 100 ms")
    }

    /// Its configuration header after the IDs (command, addresses, bus
    /// numbers, windows), to put back after it lost power.
    pub fn save_header(&self) -> [u32; 15] {
        core::array::from_fn(|i| self.read(4 + 4 * i as u8))
    }

    /// Puts back a header `save_header` kept: everything else first, the
    /// command (which turns decoding on) last. `false` if the device doesn't
    /// answer (still off).
    pub fn restore_header(&self, header: &[u32; 15]) -> bool {
        if self.read(0) & 0xFFFF == 0xFFFF {
            return false;
        }
        for (i, &value) in header.iter().enumerate().skip(1) {
            self.write(4 + 4 * i as u8, value);
        }
        self.write(COMMAND, header[0] & 0xFFFF);
        true
    }

    /// Its PCI Express link, if it has one (not a device built into the
    /// chipset): the link's power states it supports and has turned on
    /// (ASPM: bit 0 L0s, bit 1 L1), and whether the link is up.
    pub fn link_power(&self) -> Option<(u8, u8, bool)> {
        let at = self.capability(CAPABILITY_EXPRESS)?;
        // Integrated endpoints (type 9) and event collectors (10) have no link.
        let kind = (self.read(at) >> 20) & 0xF;
        if kind == 9 || kind == 10 {
            return None;
        }
        let supported = ((self.read(at + 0x0C) >> 10) & 3) as u8;
        // Link control, then link status (its negotiated width: 0 if down).
        let control = self.read(at + 0x10);
        let up = (control >> 20) & 0x3F != 0;
        Some((supported, (control & 3) as u8, up))
    }

    fn header_type(&self) -> u32 {
        (self.read(0x0C) >> 16) & 0x7F
    }

    /// The addresses of all its memory BARs that have one.
    pub fn memory_bars(&self) -> Vec<u64> {
        let count = if self.header_type() == 1 { 2 } else { 6 };
        let mut addresses = Vec::new();
        let mut index = 0;
        while index < count {
            let low = self.read(BAR0 + 4 * index);
            if low & 1 == 0 && low != 0xFFFF_FFFF {
                let wide = low & BAR_64_BIT != 0;
                let high = if wide { self.read(BAR0 + 4 * (index + 1)) as u64 } else { 0 };
                let address = high << 32 | (low & !0xF) as u64;
                if address != 0 {
                    addresses.push(address);
                }
                if wide {
                    index += 1;
                }
            }
            index += 1;
        }
        addresses
    }

    /// A bridge's windows: the address ranges it passes on to the devices
    /// behind it (memory, and prefetchable memory).
    fn windows(&self) -> Vec<(u64, u64)> {
        let memory = self.read(0x20);
        let plain = (((memory & 0xFFF0) as u64) << 16, (((memory >> 16) & 0xFFF0) as u64) << 16 | 0xF_FFFF);
        let prefetch = self.read(0x24);
        let wide = prefetch & 0xF == 1;
        let (base_high, limit_high) = if wide { (self.read(0x28) as u64, self.read(0x2C) as u64) } else { (0, 0) };
        let prefetchable = (base_high << 32 | ((prefetch & 0xFFF0) as u64) << 16, limit_high << 32 | (((prefetch >> 16) & 0xFFF0) as u64) << 16 | 0xF_FFFF);
        [plain, prefetchable].into_iter().filter(|(base, limit)| base <= limit).collect()
    }

    /// The size of memory BAR `index`, found the usual way: write all ones
    /// and see which bits stick (memory decoding off meanwhile, then
    /// everything put back). Only for a device nothing is using.
    fn bar_size(&self, index: u8) -> Option<u64> {
        let offset = BAR0 + 4 * index;
        let low = self.read(offset);
        if low & 1 != 0 {
            return None;
        }
        let wide = low & BAR_64_BIT != 0;
        let high = if wide { self.read(offset + 4) } else { 0 };
        let command = self.read(COMMAND) & 0xFFFF;
        self.write(COMMAND, command & !COMMAND_MEMORY);
        self.write(offset, 0xFFFF_FFFF);
        if wide {
            self.write(offset + 4, 0xFFFF_FFFF);
        }
        let mask_low = self.read(offset) & !0xF;
        let mask_high = if wide { self.read(offset + 4) } else { 0xFFFF_FFFF };
        self.write(offset, low);
        if wide {
            self.write(offset + 4, high);
        }
        self.write(COMMAND, command);
        let mask = (mask_high as u64) << 32 | mask_low as u64;
        (mask != 0).then(|| (!mask).wrapping_add(1))
    }

    /// Where 64-bit memory BAR `index`, which the firmware left without an
    /// address, could go, best first, as other systems give a device one:
    /// above 4 GiB, among the other devices' register blocks (so inside
    /// the range the chipset passes on to devices), and clear of all of
    /// them. `all` is every device.
    ///
    /// Only where other blocks start can be read without disturbing the
    /// devices (finding a block's size means switching it off a moment:
    /// not for the screen's), so how far each reaches is bounded instead:
    /// a block is as big as its alignment at most, and stops before the
    /// next one starts. (Missing that once put a touchpad's controller
    /// inside the graphics chip's registers.) The first places are gaps
    /// between blocks, the highest first; then below everything else.
    /// Each place still wants checking that nothing answers there
    /// (`answers_at`), for devices hidden from the bus.
    pub fn bar_places(&self, index: u8, all: &[Device]) -> Result<Vec<u64>, &'static str> {
        const FOUR_GIB: u64 = 1 << 32;
        let low = self.read(BAR0 + 4 * index);
        if low & 1 != 0 || low & BAR_64_BIT == 0 {
            return Err("its registers can't go above 4 GiB");
        }
        let size = self.bar_size(index).filter(|size| size.is_power_of_two() && (0x1000..=1 << 24).contains(size)).ok_or("its register block has an odd size")?;
        let same = |d: &Device| (d.bus, d.slot, d.function) == (self.bus, self.slot, self.function);
        // Where every other block starts, and every bridge's windows.
        let mut starts: Vec<u64> = all.iter().filter(|d| !same(d)).flat_map(Device::memory_bars).collect();
        let windows: Vec<(u64, u64)> = all.iter().filter(|d| d.class == 0x06 && d.subclass == 0x04).flat_map(|d| d.windows()).collect();
        starts.extend(windows.iter().map(|&(base, _)| base));
        starts.sort_unstable();
        starts.dedup();
        // What's taken, above 4 GiB: each block as far as it can reach, and
        // the windows.
        let mut taken: Vec<(u64, u64)> = starts
            .iter()
            .map(|&start| {
                let aligned = 1u64.checked_shl(start.trailing_zeros()).unwrap_or(u64::MAX);
                let next = starts.iter().copied().find(|&s| s > start).unwrap_or(u64::MAX);
                (start, start.saturating_add(aligned).min(next))
            })
            .chain(windows.iter().map(|&(base, limit)| (base, limit.saturating_add(1))))
            .filter(|&(_, end)| end > FOUR_GIB)
            .collect();
        taken.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (start, end) in taken {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        // (Above RAM too: below the lowest block could otherwise be RAM.)
        let floor = FOUR_GIB.max(crate::memory::top_of_ram());
        let fits = |address: u64| address >= floor;
        let mut places = Vec::new();
        // The gaps between them, the highest first (firmware puts the
        // chipset's own devices at the top, leaving such gaps: on the
        // Victus, Windows puts the touchpad's controller in the one beside
        // the Management Engine's registers)...
        for pair in merged.windows(2).rev() {
            let (gap_start, gap_end) = (pair[0].1, pair[1].0);
            let address = gap_end.saturating_sub(size) & !(size - 1);
            if address >= gap_start && fits(address) {
                places.push(address);
            }
        }
        // ...then below the lowest block, where none can reach.
        if let Some(&(lowest, _)) = merged.first() {
            let address = lowest.saturating_sub(size) & !(size - 1);
            if fits(address) {
                places.push(address);
            }
        }
        if places.is_empty() {
            return Err("there was no room clear of the other devices' registers");
        }
        Ok(places)
    }

    /// Puts memory BAR `index` (64-bit) at `address`.
    pub fn set_bar(&self, index: u8, address: u64) {
        let offset = BAR0 + 4 * index;
        let low = self.read(offset);
        self.write(offset, (address as u32 & !0xF) | (low & 0xF));
        if low & BAR_64_BIT != 0 {
            self.write(offset + 4, (address >> 32) as u32);
        }
    }

    /// Stops the device answering at its register addresses.
    pub fn disable_memory(&self) {
        let command = self.read(COMMAND) & 0xFFFF;
        self.write(COMMAND, command & !COMMAND_MEMORY);
    }

    /// Lets the device answer at its register addresses and read and write
    /// memory on its own (DMA).
    pub fn enable_memory_and_dma(&self) {
        let command = self.read(COMMAND);
        self.write(COMMAND, command | COMMAND_MEMORY | COMMAND_BUS_MASTER);
    }

    /// Switches the device to full power (D0) if it was asleep, as firmware
    /// may leave devices it didn't use.
    pub fn power_on(&self) {
        if (self.read(COMMAND) >> 16) & STATUS_CAPABILITIES == 0 {
            return;
        }
        let mut at = (self.read(CAPABILITIES) & 0xFC) as u8;
        for _ in 0..48 {
            if at == 0 {
                return;
            }
            let header = self.read(at);
            if header & 0xFF == CAPABILITY_POWER as u32 {
                let control = self.read(at + 4);
                if control & 3 != 0 {
                    // Waking from D3 resets many devices (those that don't
                    // claim "no soft reset"), which forgets the addresses
                    // the firmware gave their registers. Keep them to put
                    // back, as other systems do.
                    let bars: [u32; 6] = core::array::from_fn(|i| self.read(BAR0 + 4 * i as u8));
                    let command = self.read(COMMAND) & 0xFFFF;
                    // Leave the "PME status" bit alone: writing it clears it.
                    self.write(at + 4, control & !0x8003);
                    // The spec gives it 10 ms; some take longer, and until
                    // they're awake they answer all ones. Wait for it to
                    // say it's in D0 (up to 200 ms).
                    crate::scheduler::sleep(10);
                    for _ in 0..19 {
                        if self.read(0) & 0xFFFF != 0xFFFF && self.read(at + 4) & 3 == 0 {
                            break;
                        }
                        crate::scheduler::sleep(10);
                    }
                    for (i, &bar) in bars.iter().enumerate() {
                        let offset = BAR0 + 4 * i as u8;
                        if self.read(offset) != bar {
                            self.write(offset, bar);
                        }
                    }
                    // (Writing only the command half leaves the status bits.)
                    self.write(COMMAND, command | (self.read(COMMAND) & 0xFFFF));
                }
                return;
            }
            at = ((header >> 8) & 0xFC) as u8;
        }
    }

    pub fn description(&self) -> &'static str {
        match (self.class, self.subclass, self.interface) {
            (0x01, 0x01, _) => "IDE controller",
            (0x01, 0x06, 0x01) => "SATA controller (AHCI)",
            (0x01, 0x08, _) => "NVMe controller",
            (0x01, _, _) => "Storage controller",
            (0x02, 0x00, _) => "Ethernet controller",
            (0x02, _, _) => "Network controller",
            (0x03, _, _) => "Display controller",
            (0x04, _, _) => "Audio device",
            (0x06, 0x00, _) => "Host bridge",
            (0x06, 0x01, _) => "ISA bridge",
            (0x06, 0x04, _) => "PCI bridge",
            (0x06, _, _) => "Bridge",
            (0x0C, 0x03, _) => "USB controller",
            (0x0C, 0x05, _) => "SMBus controller",
            _ => "Other device",
        }
    }
}

/// Whether anything answers at `address` (somewhere in its first page):
/// where nothing does, reads come back all ones. For checking a place for
/// a device's registers is free before putting them there.
pub fn answers_at(address: u64) -> bool {
    let Some(page) = crate::memory::map_device_memory(address, 0x1000) else { return true };
    [0x0, 0x4, 0xFC, 0x200, 0x204, 0x2FC, 0xFFC]
        .iter()
        .any(|&offset| unsafe { ((page + offset) as *const u32).read_volatile() } != u32::MAX)
}

/// Every device on every bus. The buses are scanned once, the first time
/// (that's tens of thousands of slow port reads); devices don't come and
/// go after that.
pub fn devices() -> Vec<Device> {
    static FOUND: spin::Once<Vec<Device>> = spin::Once::new();
    FOUND.call_once(scan).clone()
}

/// Finds every device on every bus.
fn scan() -> Vec<Device> {
    let mut found = Vec::new();
    for bus in 0..=255 {
        for slot in 0..32 {
            for function in 0..8 {
                let id = read(bus, slot, function, 0);
                if id & 0xFFFF == 0xFFFF {
                    // Nothing here. If function 0 is missing, so is the device.
                    if function == 0 {
                        break;
                    }
                    continue;
                }
                let class = read(bus, slot, function, 0x08);
                found.push(Device {
                    bus,
                    slot,
                    function,
                    vendor: id as u16,
                    device: (id >> 16) as u16,
                    class: (class >> 24) as u8,
                    subclass: (class >> 16) as u8,
                    interface: (class >> 8) as u8,
                });
                // Only multi-function devices have functions beyond 0.
                let header_type = (read(bus, slot, 0, 0x0C) >> 16) as u8;
                if function == 0 && header_type & 0x80 == 0 {
                    break;
                }
            }
        }
    }
    found
}
