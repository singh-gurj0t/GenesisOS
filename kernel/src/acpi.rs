//! Reads the ACPI tables the firmware leaves behind to describe the
//! hardware: the MADT ("APIC" table), which lists the CPU cores and
//! interrupt controllers, and the FADT ("FACP"), which says how to turn the
//! computer off.

use alloc::vec::Vec;

use spin::Once;

use crate::cpu;
use crate::memory::phys_to_virt;

/// What it takes to turn the computer off: the power-management control
/// ports, and the "sleep type" each needs for soft-off (S5).
#[derive(Clone, Copy)]
struct PowerOff {
    pm1a: u16,
    pm1b: u16,
    sleep_a: u16,
    sleep_b: u16,
}

static POWER_OFF: Once<PowerOff> = Once::new();

/// Where the firmware's events are, from the FADT: the switch into ACPI
/// mode, and the power button's status bit.
#[derive(Clone, Copy)]
pub struct Events {
    /// Writing `acpi_enable` here asks the firmware to hand events over.
    pub smi_command: u16,
    pub acpi_enable: u8,
    /// PM1's event block: status (the power button's is bit 8), then enables.
    pub pm1_events: u16,
    /// How long that block is (the enables are its second half).
    pub pm1_length: u8,
    /// PM1's control register: bit 0 says ACPI mode is on.
    pub pm1_control: u16,
    /// The power button is a device of its own (else the fixed bit above).
    pub power_button_device: bool,
}

static EVENTS: Once<Events> = Once::new();

pub fn events() -> Option<Events> {
    EVENTS.get().copied()
}
/// The ACPI power-management timer: its I/O port, and whether it counts
/// 32 bits (otherwise 24). It ticks 3,579,545 times a second on every PC.
static PM_TIMER: Once<(u16, bool)> = Once::new();

/// The HPET (high precision event timer): where its registers are.
static HPET: Once<u64> = Once::new();

/// The AML tables (the DSDT and SSDTs), which describe the devices that
/// aren't found any other way, such as touchpads.
static AML: Once<Vec<&'static [u8]>> = Once::new();

/// Every table: signature, the maker's ID and the table's ID.
static TABLES: Once<Vec<alloc::string::String>> = Once::new();

/// The low-power idle table (LPIT), if there's one: where the firmware says
/// to count how long the platform spent in its low-power idle states
/// (S0ix), which shows whether sleeping really reached them.
static LPIT: Once<&'static [u8]> = Once::new();

/// The LPIT, headers and all.
pub fn lpit() -> Option<&'static [u8]> {
    LPIT.get().copied()
}

/// Whether the FADT says the platform's low-power idle in S0 (S0ix) is
/// as good as S3 or better: such PCs sleep by idling (suspend-to-idle).
static LOW_POWER_S0: Once<bool> = Once::new();

pub fn low_power_s0() -> bool {
    LOW_POWER_S0.get().copied().unwrap_or(false)
}

/// Whether the FADT says the operating system mustn't turn on PCI
/// Express link power saving (ASPM) itself (its "no ASPM" boot flag): the
/// firmware's own setting stays, as Linux leaves it then.
static ASPM_FIRMWARE_ONLY: Once<bool> = Once::new();

pub fn aspm_firmware_only() -> bool {
    ASPM_FIRMWARE_ONLY.get().copied().unwrap_or(false)
}

/// The ACPI tables the firmware provided, for the hardware report.
pub fn tables() -> Vec<alloc::string::String> {
    TABLES.get().cloned().unwrap_or_default()
}

/// The DSDT and SSDTs, headers and all.
pub fn aml_tables() -> Vec<&'static [u8]> {
    AML.get().cloned().unwrap_or_default()
}

/// The HPET's register block, if the firmware described one.
pub fn hpet() -> Option<u64> {
    HPET.get().copied()
}

/// The power-management timer's port and the mask of its counting bits,
/// if the firmware described one.
pub fn pm_timer() -> Option<(u16, u32)> {
    PM_TIMER.get().map(|&(port, wide)| (port, if wide { u32::MAX } else { 0x00FF_FFFF }))
}
/// Written with the sleep type, starts the sleep.
const SLEEP_ENABLE: u16 = 1 << 13;

/// Length of the header every ACPI table starts with.
const HEADER_LEN: usize = 36;

#[derive(Clone, Copy)]
pub struct IoApic {
    pub address: u64,
    /// The first interrupt input ("global system interrupt") it handles.
    pub gsi_base: u32,
}

/// An old-style ISA interrupt that is wired up differently from the default.
#[derive(Clone, Copy)]
pub struct Override {
    pub irq: u8,
    pub gsi: u32,
    pub active_low: bool,
    pub level_triggered: bool,
}

pub struct Madt {
    pub local_apic: u64,
    /// The APIC ID of each usable CPU core.
    pub cpus: Vec<u32>,
    pub io_apics: Vec<IoApic>,
    pub overrides: Vec<Override>,
}

static MADT: Once<Madt> = Once::new();

pub fn madt() -> &'static Madt {
    MADT.get().expect("ACPI tables not read yet")
}

/// Finds and reads the MADT, starting from the root pointer the firmware
/// gave the bootloader.
pub fn init(rsdp: u64) -> Result<&'static Madt, &'static str> {
    if rsdp == 0 {
        return Err("the firmware provided no ACPI tables");
    }
    unsafe {
        let rsdp = phys_to_virt(rsdp) as *const u8;
        if read::<[u8; 8]>(rsdp, 0) != *b"RSD PTR " {
            return Err("the ACPI root pointer is invalid");
        }
        // ACPI 2.0 and later have a root table with 64-bit pointers (XSDT).
        let (root, entry_size) = if read::<u8>(rsdp, 15) >= 2 {
            (read::<u64>(rsdp, 24), 8)
        } else {
            (read::<u32>(rsdp, 16) as u64, 4)
        };
        let root = phys_to_virt(root) as *const u8;
        let entries = (read::<u32>(root, 4) as usize - HEADER_LEN) / entry_size;
        let mut madt = None;
        let mut aml = Vec::new();
        let mut names = Vec::new();
        let whole = |table: *const u8| core::slice::from_raw_parts(table, read::<u32>(table, 4) as usize);
        let text = |bytes: &[u8]| alloc::string::String::from_utf8_lossy(bytes).trim_end_matches(['\0', ' ']).replace('\0', " ");
        for i in 0..entries {
            let offset = HEADER_LEN + i * entry_size;
            let table = if entry_size == 8 { read::<u64>(root, offset) } else { read::<u32>(root, offset) as u64 };
            let table = phys_to_virt(table) as *const u8;
            let header = core::slice::from_raw_parts(table, HEADER_LEN);
            names.push(alloc::format!("{} ({} {}, {} bytes)", text(&header[0..4]), text(&header[10..16]), text(&header[16..24]), read::<u32>(table, 4)));
            match &read::<[u8; 4]>(table, 0) {
                b"APIC" => madt = Some(MADT.call_once(|| parse_madt(table))),
                b"HPET" => {
                    // A Generic Address Structure: memory (space 0), then the address.
                    if read::<u8>(table, 40) == 0 {
                        let address = read::<u64>(table, 44);
                        if address != 0 {
                            HPET.call_once(|| address);
                        }
                    }
                }
                b"SSDT" => aml.push(whole(table)),
                b"LPIT" => {
                    LPIT.call_once(|| whole(table));
                }
                b"FACP" => {
                    let length = read::<u32>(table, 4) as usize;
                    let wide_dsdt = if length >= 148 { read::<u64>(table, 140) } else { 0 };
                    let dsdt = if wide_dsdt != 0 { wide_dsdt } else { read::<u32>(table, 40) as u64 };
                    if dsdt != 0 {
                        let table = phys_to_virt(dsdt) as *const u8;
                        let header = core::slice::from_raw_parts(table, HEADER_LEN);
                        names.push(alloc::format!("DSDT ({} {}, {} bytes)", text(&header[10..16]), text(&header[16..24]), read::<u32>(table, 4)));
                        aml.insert(0, whole(table));
                    }
                    if let Some(power_off) = parse_fadt(table) {
                        POWER_OFF.call_once(|| power_off);
                    }
                    let flags = if length >= 116 { read::<u32>(table, 112) } else { 0 };
                    LOW_POWER_S0.call_once(|| flags & (1 << 21) != 0);
                    // IA-PC boot flags (byte 109): bit 4, no ASPM.
                    let boot_flags = if length >= 111 { read::<u16>(table, 109) } else { 0 };
                    ASPM_FIRMWARE_ONLY.call_once(|| boot_flags & (1 << 4) != 0);
                    EVENTS.call_once(|| Events {
                        smi_command: read::<u32>(table, 48) as u16,
                        acpi_enable: read::<u8>(table, 52),
                        pm1_events: read::<u32>(table, 56) as u16,
                        pm1_length: read::<u8>(table, 88),
                        pm1_control: read::<u32>(table, 64) as u16,
                        power_button_device: flags & (1 << 4) != 0,
                    });
                    let port = read::<u32>(table, 76) as u16;
                    let wide = read::<u32>(table, 4) >= 116 && read::<u32>(table, 112) & (1 << 8) != 0;
                    if port != 0 {
                        PM_TIMER.call_once(|| (port, wide));
                    }
                }
                _ => {}
            }
        }
        AML.call_once(|| aml);
        TABLES.call_once(|| names);
        madt.ok_or("the ACPI tables have no MADT")
    }
}

/// Turns the computer off, if the firmware's tables said how (or it's
/// QEMU). Everything should be saved first. Returns if it didn't work.
pub fn power_off() {
    unsafe {
        if let Some(power) = POWER_OFF.get() {
            cpu::outw(power.pm1a, power.sleep_a << 10 | SLEEP_ENABLE);
            if power.pm1b != 0 {
                cpu::outw(power.pm1b, power.sleep_b << 10 | SLEEP_ENABLE);
            }
        }
        // QEMU's own power ports, should the tables not have said.
        cpu::outw(0x604, 0x2000);
        cpu::outw(0xB004, 0x2000);
    }
}

/// Reads the FADT's power-management ports, and the soft-off sleep type
/// from the DSDT it points to.
unsafe fn parse_fadt(table: *const u8) -> Option<PowerOff> {
    unsafe {
        let length = read::<u32>(table, 4) as usize;
        let pm1a = read::<u32>(table, 64) as u16;
        let pm1b = read::<u32>(table, 68) as u16;
        let wide_dsdt = if length >= 148 { read::<u64>(table, 140) } else { 0 };
        let dsdt = if wide_dsdt != 0 { wide_dsdt } else { read::<u32>(table, 40) as u64 };
        if dsdt == 0 || pm1a == 0 {
            return None;
        }
        let dsdt = phys_to_virt(dsdt) as *const u8;
        let aml = core::slice::from_raw_parts(dsdt, read::<u32>(dsdt, 4) as usize);
        let (sleep_a, sleep_b) = find_soft_off(aml)?;
        Some(PowerOff { pm1a, pm1b, sleep_a, sleep_b })
    }
}

/// Finds the `_S5` object in the DSDT's AML bytecode: a package whose first
/// two numbers are the sleep types for soft-off.
fn find_soft_off(aml: &[u8]) -> Option<(u16, u16)> {
    const PACKAGE: u8 = 0x12;
    let mut at = aml.windows(4).position(|w| w == b"_S5_")? + 4;
    if *aml.get(at)? != PACKAGE {
        return None;
    }
    // The package's length takes 1 to 4 bytes; the top two bits of the first
    // say how many more. Then comes the number of elements.
    at += 1;
    at += 1 + (*aml.get(at)? >> 6) as usize + 1;
    let mut number = || -> Option<u16> {
        let op = *aml.get(at)?;
        at += 1;
        Some(match op {
            0x00 => 0,
            0x01 => 1,
            0xFF => 0xFF,
            0x0A => {
                at += 1;
                *aml.get(at - 1)? as u16
            }
            0x0B => {
                at += 2;
                u16::from_le_bytes([*aml.get(at - 2)?, *aml.get(at - 1)?])
            }
            _ => return None,
        })
    };
    let sleep_a = number()?;
    Some((sleep_a, number().unwrap_or(0)))
}

unsafe fn read<T: Copy>(base: *const u8, offset: usize) -> T {
    unsafe { base.add(offset).cast::<T>().read_unaligned() }
}

unsafe fn parse_madt(table: *const u8) -> Madt {
    unsafe {
        let length = read::<u32>(table, 4) as usize;
        let mut madt = Madt {
            local_apic: read::<u32>(table, HEADER_LEN) as u64,
            cpus: Vec::new(),
            io_apics: Vec::new(),
            overrides: Vec::new(),
        };
        // Entries start after the header, the local APIC address and flags.
        let mut offset = HEADER_LEN + 8;
        while offset + 2 <= length {
            let entry = table.add(offset);
            let entry_len = read::<u8>(entry, 1) as usize;
            if entry_len < 2 {
                break;
            }
            // Flag bits 0 and 1: the core is enabled, or can be.
            let mut add_cpu = |id: u32, flags: u32| {
                if flags & 0b11 != 0 && !madt.cpus.contains(&id) {
                    madt.cpus.push(id);
                }
            };
            match read::<u8>(entry, 0) {
                0 => add_cpu(read::<u8>(entry, 3) as u32, read::<u32>(entry, 4)),
                1 => madt.io_apics.push(IoApic {
                    address: read::<u32>(entry, 4) as u64,
                    gsi_base: read::<u32>(entry, 8),
                }),
                2 => {
                    let flags = read::<u16>(entry, 8);
                    madt.overrides.push(Override {
                        irq: read::<u8>(entry, 3),
                        gsi: read::<u32>(entry, 4),
                        active_low: flags & 0b11 == 0b11,
                        level_triggered: (flags >> 2) & 0b11 == 0b11,
                    });
                }
                5 => madt.local_apic = read::<u64>(entry, 4),
                9 => add_cpu(read::<u32>(entry, 4), read::<u32>(entry, 8)),
                _ => {}
            }
            offset += entry_len;
        }
        madt
    }
}
