//! Bluetooth, its first stage: the controller found on USB (the USB driver
//! carries its commands, events and data: see `usb`), then, on Intel's
//! (`genesis_bluetooth::intel`), its firmware sent and started, its device
//! configuration given, and its Bluetooth version read. `bluetooth start`
//! does it, saying each step (in the hardware report too); nothing is done
//! with Bluetooth until then. Finding devices, pairing and connections
//! come later (docs/networking.md has the plan).
//!
//! The firmware files (`ibt-*.sfi` and `.ddc`) are Intel's, from
//! linux-firmware, read from the boot drive's genesis\firmware folder (as
//! the Wi-Fi card's are). The controller checks Intel's signature on the
//! firmware itself before it runs any of it.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use genesis_bluetooth::hci::{self, Assembler, Event};
use genesis_bluetooth::intel::{self, VendorEvent};

use crate::sync::Mutex;
use crate::{fs, interrupts, scheduler, usb};

/// Where firmware files go on the boot drive.
const FOLDER: &str = "/boot/genesis/firmware";

/// Events from the controller (whole ones), oldest first.
static EVENTS: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
/// Pieces of events from the interrupt endpoint, and (in Intel's
/// bootloader) the bulk one.
static PIECES: Mutex<(Assembler, Assembler)> = Mutex::new((Assembler::new(), Assembler::new()));
/// Whether the bulk endpoint brings events (Intel's bootloader) rather
/// than data.
static BULK_EVENTS: AtomicBool = AtomicBool::new(true);
/// Data bytes heard (connections' data, which nothing reads yet).
static DATA_BYTES: AtomicU64 = AtomicU64::new(0);
/// What the last `bluetooth start` did, step by step.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// A start is under way.
static STARTING: AtomicBool = AtomicBool::new(false);

/// From the USB driver: what came from the controller's interrupt
/// endpoint, or (`bulk`) its bulk one.
pub fn received(bulk: bool, data: &[u8]) {
    if bulk && !BULK_EVENTS.load(SeqCst) {
        DATA_BYTES.fetch_add(data.len() as u64, SeqCst);
        return;
    }
    let events = {
        let mut pieces = PIECES.lock();
        if bulk { pieces.1.add(data) } else { pieces.0.add(data) }
    };
    let mut queue = EVENTS.lock();
    for event in events {
        if queue.len() >= 64 {
            queue.pop_front();
        }
        queue.push_back(event);
    }
}

/// From the USB driver: the controller went.
pub fn unplugged() {
    EVENTS.lock().clear();
    BULK_EVENTS.store(true, SeqCst);
}

fn now_ms() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

/// Waits up to `ms` for an event `wanted` picks out (and returns what it
/// says), dropping the others but noting vendor events in `vendor`.
fn wait_for<T>(ms: u64, vendor: &mut Vec<VendorEvent>, mut wanted: impl FnMut(&Event) -> Option<T>) -> Option<T> {
    let until = now_ms() + ms;
    loop {
        while let Some(packet) = EVENTS.lock().pop_front() {
            let Some(event) = hci::event(&packet) else { continue };
            if let Event::Vendor(parameters) = &event
                && let Some(seen) = intel::vendor_event(parameters)
            {
                vendor.push(seen);
            }
            if let Some(found) = wanted(&event) {
                return Some(found);
            }
        }
        if now_ms() > until {
            return None;
        }
        scheduler::sleep(1);
    }
}

/// Sends a command (on the bulk endpoint, for `bulk`) and waits for it to
/// complete; returns what it returned.
fn command(opcode: u16, parameters: &[u8], bulk: bool, vendor: &mut Vec<VendorEvent>) -> Result<Vec<u8>, String> {
    let packet = hci::command(opcode, parameters);
    let sent = if bulk { usb::bluetooth_bulk(&packet) } else { usb::bluetooth_command(&packet) };
    sent.map_err(|why| format!("command {opcode:#06x}: {why}"))?;
    let answer = wait_for(2000, vendor, |event| match event {
        Event::Complete { opcode: done, returned } if *done == opcode => Some(Ok(returned.clone())),
        Event::Status { opcode: done, status } if *done == opcode && *status != 0 => Some(Err(*status)),
        _ => None,
    });
    match answer {
        Some(Ok(returned)) => Ok(returned),
        Some(Err(status)) => Err(format!("command {opcode:#06x} was refused (status {status:#04x})")),
        None => Err(format!("command {opcode:#06x} got no answer within 2 seconds")),
    }
}

fn read_file(name: &str) -> Option<Vec<u8>> {
    fs::read(&format!("{FOLDER}/{name}")).ok()
}

/// What `bluetooth` says: the controller, and what the last start did.
pub fn status() -> Vec<String> {
    let mut lines = Vec::new();
    match usb::bluetooth() {
        Some((vendor, product, port)) => {
            let maker = if vendor == 0x8087 { "Intel" } else { "made by someone Genesis doesn't know" };
            lines.push(format!("Bluetooth: a controller on USB port {port} ({maker}, {vendor:04x}:{product:04x}). 'bluetooth start' starts it (its firmware, then its version)."));
        }
        None => lines.push(String::from("Bluetooth: no controller found (Genesis knows USB ones).")),
    }
    let log = LOG.lock();
    if !log.is_empty() {
        lines.push(String::from("Its last start:"));
        lines.extend(log.iter().cloned());
    }
    let data = DATA_BYTES.load(SeqCst);
    if data > 0 {
        lines.push(format!("Data heard since: {data} bytes (nothing reads it yet)."));
    }
    lines
}

/// `bluetooth start`: starts the controller, saying how in its log (and
/// the hardware report's), which it returns.
pub fn start() -> Vec<String> {
    if STARTING.swap(true, SeqCst) {
        return alloc::vec![String::from("Bluetooth is already starting.")];
    }
    let mut log = Vec::new();
    let result = start_steps(&mut log);
    if let Err(why) = result {
        log.push(format!("Stopped: {why}."));
    }
    *LOG.lock() = log.clone();
    let _ = crate::report::save();
    crate::storage::flush_all();
    STARTING.store(false, SeqCst);
    log
}

fn start_steps(log: &mut Vec<String>) -> Result<(), String> {
    let (vendor_id, product, port) = usb::bluetooth().ok_or("there's no Bluetooth controller on USB")?;
    log.push(format!("1. A controller on USB port {port} ({vendor_id:04x}:{product:04x})."));
    if vendor_id != 0x8087 {
        return Err(String::from("it isn't Intel's, and Genesis only knows how to start Intel's so far"));
    }
    EVENTS.lock().clear();
    {
        let mut pieces = PIECES.lock();
        pieces.0.clear();
        pieces.1.clear();
    }
    BULK_EVENTS.store(true, SeqCst);
    let mut vendor = Vec::new();

    // 2. What it is, and which firmware it needs.
    let returned = command(intel::READ_VERSION, &[0xFF], false, &mut vendor)?;
    let version = intel::version(&returned).ok_or_else(|| format!("its version answer didn't read right ({} bytes)", returned.len()))?;
    let (sfi, ddc) = (version.file_name("sfi"), version.file_name("ddc"));
    log.push(format!(
        "2. Intel {} (variant {:#04x}, CNVi {:#010x}, CNVR {:#010x}), running {}; secure boot {}, engine {}; it needs {sfi} and {ddc}.",
        version.variant_name(),
        version.variant(),
        version.cnvi_top,
        version.cnvr_top,
        version.image_name(),
        if version.secure_boot != 0 { "on" } else { "off" },
        if version.sbe_type == 0 { "RSA" } else { "ECDSA" },
    ));

    // 3. The firmware, unless it's running already.
    if version.image == intel::OPERATIONAL {
        log.push(String::from("3. It's running its firmware already (loaded before Genesis started): nothing to send."));
        BULK_EVENTS.store(false, SeqCst);
    } else {
        if !version.supported() {
            return Err(format!("Genesis doesn't know how to start this variant ({:#04x}) yet", version.variant()));
        }
        let file = read_file(&sfi).ok_or_else(|| format!("{sfi} isn't in genesis\\firmware on the boot drive (it's in linux-firmware's intel folder)"))?;
        let download = intel::download(&file, &version).map_err(String::from)?;
        let (number, week, year) = download.build;
        if download.already_loaded(&version) {
            log.push(format!("3. Its bootloader has this firmware's build already ({number}, week {week} of 20{year:02}): only starting it."));
        } else {
            let started = now_ms();
            for packet in &download.commands {
                // In the bootloader, secure send goes on the bulk endpoint.
                let (opcode, parameters) = (u16::from_le_bytes([packet[0], packet[1]]), &packet[3..]);
                command(opcode, parameters, true, &mut vendor).map_err(|why| format!("sending {sfi}: {why}"))?;
            }
            // It checks it, and says so (perhaps already, with the last
            // fragment's answer).
            let checked = |v: &VendorEvent| match v {
                VendorEvent::SecureSendResult(result) => Some(*result),
                _ => None,
            };
            let result = match vendor.iter().find_map(checked) {
                Some(result) => Some(result),
                None => wait_for(5000, &mut vendor, |event| match event {
                    Event::Vendor(parameters) => intel::vendor_event(parameters).and_then(|v| checked(&v)),
                    _ => None,
                }),
            };
            match result {
                Some(0) => {}
                Some(code) => return Err(format!("it turned the firmware down (result {code:#04x})")),
                None => return Err(String::from("it didn't say whether it took the firmware")),
            }
            log.push(format!(
                "3. Sent {sfi} ({} KB, build {number}, week {week} of 20{year:02}) in {} commands in {} ms; it checked it and took it.",
                download.bytes / 1024,
                download.commands.len(),
                now_ms() - started
            ));
        }
        // 4. Started: an Intel Reset into it, then its "booted" event.
        vendor.clear();
        let started = now_ms();
        let packet = hci::command(intel::RESET, &intel::reset(download.boot_address));
        usb::bluetooth_command(&packet).map_err(|why| format!("starting the firmware: {why}"))?;
        let booted = wait_for(5000, &mut vendor, |event| match event {
            Event::Vendor(parameters) => (intel::vendor_event(parameters) == Some(VendorEvent::Bootup)).then_some(()),
            _ => None,
        });
        if booted.is_none() {
            return Err(String::from("its firmware didn't say it had started within 5 seconds"));
        }
        BULK_EVENTS.store(false, SeqCst);
        log.push(format!("4. Started it at {:#010x}: it said so after {} ms.", download.boot_address, now_ms() - started));
        let returned = command(intel::READ_VERSION, &[0xFF], false, &mut vendor)?;
        if let Some(now) = intel::version(&returned) {
            log.push(format!("   Now running {} (build {}, type {}).", now.image_name(), now.build_number, now.build_type));
        }
    }

    // 5. Its device configuration (it works without, Linux says).
    match read_file(&ddc) {
        Some(file) => match intel::ddc_commands(&file) {
            Ok(commands) => {
                let mut sent = 0;
                for packet in &commands {
                    match command(intel::WRITE_DDC, &packet[3..], false, &mut vendor) {
                        Ok(_) => sent += 1,
                        Err(why) => {
                            log.push(format!("5. Its configuration ({ddc}): {why}."));
                            break;
                        }
                    }
                }
                if sent == commands.len() {
                    log.push(format!("5. Gave it its configuration ({ddc}, {} records).", commands.len()));
                }
            }
            Err(why) => log.push(format!("5. Its configuration ({ddc}): {why}.")),
        },
        None => log.push(format!("5. {ddc} isn't on the boot drive: it works without it.")),
    }

    // 6. What Bluetooth it is, and its address.
    let returned = command(hci::READ_LOCAL_VERSION, &[], false, &mut vendor)?;
    let local = hci::local_version(&returned).ok_or("its version (Read Local Version Information) didn't read right")?;
    let address = command(hci::READ_BD_ADDR, &[], false, &mut vendor).ok().and_then(|r| hci::address(&r));
    log.push(format!(
        "6. Bluetooth {} (HCI version {}, revision {:#06x}; LMP subversion {:#06x}, maker {}); its address is {}.",
        hci::version_name(local.hci),
        local.hci,
        local.hci_revision,
        local.lmp_subversion,
        if local.manufacturer == 2 { String::from("Intel") } else { format!("{:#06x}", local.manufacturer) },
        address.unwrap_or_else(|| String::from("unread"))
    ));
    log.push(String::from("Bluetooth's first stage is done: finding devices and pairing come next."));
    Ok(())
}
