//! The hardware report: what Genesis found on this computer and how each
//! driver got on, saved as a text file on the GENESIS drive. Trying Genesis
//! on a new PC from a USB stick, the stick comes back with the whole story,
//! readable on any other computer: the boot log, every PCI and USB device,
//! the disks, the network, the Wi-Fi card, the touchpad search, the ACPI
//! tables.
//!
//! It's saved once the drives are mounted, again a little later (when the
//! network and touchpad have had time to settle), and whenever the `report`
//! command asks.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::block::SECTOR_SIZE;
use crate::{acpi, console, fs, interrupts, keyboard, laptop, memory, net, pci, rtc, scheduler, storage, touchpad, usb, wifi};

pub const PATH: &str = "/data/genesis/hardware-report.txt";

/// Starts the thread that saves the report at boot and after things settle.
pub fn start() {
    if let Some(thread) = scheduler::spawn("report", run, 0) {
        scheduler::detach(thread);
    }
}

fn run(_: usize) {
    let _ = save();
    scheduler::sleep(20_000);
    let _ = save();
}

/// Writes the report to the GENESIS drive. Returns its size.
pub fn save() -> Result<usize, &'static str> {
    if !fs::writable("/data") {
        return Err("there's no GENESIS drive to save it on");
    }
    if !fs::exists("/data/genesis") {
        fs::make_dir("/data/genesis")?;
    }
    let text = text();
    fs::write(PATH, text.as_bytes())?;
    Ok(text.len())
}

/// The processor's name, from CPUID.
fn processor() -> String {
    let cpuid = |leaf: u32| {
        let (eax, ebx, ecx, edx): (u32, u32, u32, u32);
        unsafe {
            core::arch::asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) ebx, inout("eax") leaf => eax, inout("ecx") 0 => ecx, out("edx") edx);
        }
        [eax, ebx, ecx, edx]
    };
    if cpuid(0x8000_0000)[0] < 0x8000_0004 {
        return String::from("unknown");
    }
    let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004).flat_map(|leaf| cpuid(leaf).into_iter().flat_map(u32::to_le_bytes)).collect();
    String::from_utf8_lossy(&bytes).trim_matches(['\0', ' ']).into()
}

/// The report itself.
pub fn text() -> String {
    let mut out = String::new();
    let now = rtc::now();
    let seconds = interrupts::ticks() / interrupts::TIMER_HZ;
    let _ = writeln!(out, "{} {} hardware report", crate::OS_NAME, crate::OS_VERSION);
    let _ = writeln!(
        out,
        "Written {}-{:02}-{:02} {:02}:{:02} (the PC's clock), {} min {} s after starting",
        now.year, now.month, now.day, now.hour, now.minute, seconds / 60, seconds % 60
    );

    section(&mut out, "Processor and memory");
    let memory = memory::stats();
    let _ = writeln!(out, "Processor: {}", processor());
    if let Some(speed) = crate::cpu::busy_speed_mhz(20) {
        let kind = crate::cpu::core_kind();
        let on = if kind.is_empty() { String::new() } else { format!(" ({kind})") };
        let _ = writeln!(out, "Speed: {} when busy, on the core writing this{on}", crate::cpu::ghz_text(speed));
    }
    let _ = writeln!(out, "Memory: {} MiB managed, {} MiB free", memory.total >> 20, memory.free >> 20);

    section(&mut out, "Boot log and notices");
    out.push_str(&console::system_log());

    section(&mut out, "PCI devices");
    for device in pci::devices() {
        let _ = writeln!(
            out,
            "{:02x}:{:02x}.{}  {:04x}:{:04x}  class {:02x}{:02x}{:02x}  {}",
            device.bus, device.slot, device.function, device.vendor, device.device, device.class, device.subclass, device.interface, device.description()
        );
    }

    section(&mut out, "USB");
    match usb::describe() {
        None => out.push_str("No USB controller.\n"),
        Some(lines) if lines.is_empty() => out.push_str("Nothing plugged in.\n"),
        Some(lines) => lines.iter().for_each(|line| out.push_str(&format!("{line}\n"))),
    }

    section(&mut out, "Disks");
    let mounts = fs::mounts();
    for disk in storage::disks() {
        let _ = writeln!(out, "{}: {}, {} MiB", disk.name, disk.model, disk.device.sectors() * SECTOR_SIZE as u64 >> 20);
        for volume in storage::volumes(&disk) {
            let places: Vec<String> = mounts.iter().filter(|m| m.source == volume.name).map(|m| format!("/{}{}", m.name, if m.read_only { " (read-only)" } else { "" })).collect();
            let kind = mounts.iter().find(|m| m.source == volume.name).map_or("no filesystem Genesis knows", |m| m.kind());
            let at = if places.is_empty() { String::new() } else { format!(", at {}", places.join(" and ")) };
            let _ = writeln!(out, "  {}: {} MiB, {kind}{at}", volume.name, volume.device.sectors() * SECTOR_SIZE as u64 >> 20);
        }
    }

    section(&mut out, "Network");
    let network = net::with(|net| {
        let (card, errors) = net.card();
        let mut text = format!("Card: {card}, address {}\n", net::mac_text(&net.mac));
        let link = if net.through_wifi() { "Wi-Fi link" } else if net.through_phone() { "Phone link" } else { "Cable" };
        let _ = writeln!(text, "{link}: {}", match (net.link_up(), net.speed()) {
            (true, Some(speed)) => format!("connected, {speed}"),
            (true, None) => String::from("connected"),
            (false, _) => String::from("unplugged"),
        });
        match net.config {
            Some(config) => {
                let _ = writeln!(text, "Address: {} from DHCP, router {}", net::ip_text(&config.ip), net::ip_text(&config.gateway));
            }
            None => text.push_str("Address: none yet\n"),
        }
        let _ = writeln!(text, "Packets: {} in, {} out, {errors} dropped", net.received, net.sent);
        text
    });
    out.push_str(&network.unwrap_or_else(|| String::from("No network card in use.\n")));

    section(&mut out, "Wi-Fi");
    wifi::status().iter().for_each(|line| out.push_str(&format!("{line}\n")));

    section(&mut out, "Bluetooth");
    crate::bluetooth::status().iter().for_each(|line| out.push_str(&format!("{line}\n")));

    section(&mut out, "Power");
    crate::energy::report().iter().for_each(|line| out.push_str(&format!("{line}\n")));

    section(&mut out, "Graphics (the GPU)");
    crate::gpu::describe().iter().for_each(|line| out.push_str(&format!("{line}\n")));

    section(&mut out, "Drawing (since starting, or since `frames` last asked)");
    for line in crate::gui::profile::report() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "Touchpad");
    let lines = touchpad::status();
    if lines.is_empty() {
        out.push_str("Not looked for: no Intel serial (I2C) controllers.\n");
    }
    lines.iter().for_each(|line| out.push_str(&format!("{line}\n")));
    if let Some(line) = touchpad::evenness() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "Battery, charger and keys (through the firmware's AML)");
    let lines = laptop::report();
    if lines.is_empty() {
        out.push_str("Not looked at yet.
");
    }
    lines.iter().for_each(|line| out.push_str(&format!("{line}
")));
    let unknown = keyboard::unknown_keys();
    if !unknown.is_empty() {
        let codes: Vec<String> = unknown.iter().map(|&(code, at)| format!("E0 {code:02X} at {}.{:02} s", at / 1000, at % 1000 / 10)).collect();
        let _ = writeln!(out, "Keys pressed that Genesis doesn't know: {}", codes.join(", "));
    }
    let (asked, taken) = keyboard::lights_counts();
    if asked > 0 {
        let _ = writeln!(out, "Keyboard lights (Caps Lock): set {asked} times, taken {taken} times");
    }

    section(&mut out, "ACPI tables");
    acpi::tables().iter().for_each(|table| out.push_str(&format!("{table}\n")));
    out
}

fn section(out: &mut String, title: &str) {
    let _ = write!(out, "\n== {title} ==\n");
}
