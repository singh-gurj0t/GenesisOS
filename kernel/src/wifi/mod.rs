//! Wi-Fi cards: found, and what they'd need. Genesis has no driver for one
//! yet (see the genesis-wifi crate for why, and its first pieces). This
//! finds Intel's cards, reads which chip and radio each has (reading only:
//! nothing in the card is started or changed), names the firmware file that
//! chip runs, and checks the boot drive's genesis\firmware folder for it
//! and for the radio settings that go with it. Until there's a driver, a
//! phone sharing its connection over USB gets Genesis online.
//!
//! The firmware files aren't on Genesis's signed list: the card checks
//! Intel's signature on the firmware itself before it runs any of it.
//!
//! `wifi start` goes further, on the AX211: it starts the card with its
//! firmware and radio settings, and stops it again ([`card`]).

mod card;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use genesis_wifi::chip::{self, CSR_HW_REV, CSR_HW_RF_ID, Chip, NEWEST_API, OLDEST_API};
use genesis_wifi::firmware::{self, Image, Part};
use genesis_wifi::pnvm;
use spin::Mutex;

use crate::{fs, memory, pci};

/// Where firmware files go on the boot drive.
const FOLDER: &str = "/boot/genesis/firmware";

const TETHERING: &str = "To get online without a cable: plug in a phone with a USB cable and turn on USB tethering.";

static REPORT: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The card found, for `wifi start`.
static CARD: Mutex<Option<(pci::Device, Chip)>> = Mutex::new(None);
/// How the last `wifi start` went.
static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static STARTING: AtomicBool = AtomicBool::new(false);

/// What the firmware files on the boot drive hold, once they've been found.
static FIRMWARE: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// What was found, for the `wifi` command and the hardware report. The
/// firmware is looked for now, not at boot: a USB stick Genesis started
/// from is only mounted once its USB controller has found it, after the
/// cards are looked at.
pub fn status() -> Vec<String> {
    let mut lines = REPORT.lock().clone();
    let card = CARD.lock().clone();
    match card {
        Some((_, chip)) => lines.extend(firmware_lines(&chip)),
        None if lines.is_empty() => {
            lines.push(String::from("No Wi-Fi card found."));
            on_drive(&mut lines);
        }
        None => {}
    }
    lines.push(match lines.first().is_some_and(|line| line.starts_with("No Wi-Fi card")) {
        true => String::from(TETHERING),
        false => format!("Genesis can't use Wi-Fi yet. {TETHERING}"),
    });
    let started = STARTED.lock();
    if !started.is_empty() {
        lines.push(String::from("The last 'wifi start':"));
        lines.extend(started.iter().cloned());
    }
    lines
}

/// What the firmware for `chip` on the boot drive holds (kept once found).
fn firmware_lines(chip: &Chip) -> Vec<String> {
    if let Some(lines) = FIRMWARE.lock().clone() {
        return lines;
    }
    let mut lines = Vec::new();
    if look_for_firmware(chip, &mut lines).is_ok() {
        *FIRMWARE.lock() = Some(lines.clone());
    }
    lines
}

/// Starts the Wi-Fi card with its firmware, as far as Genesis can yet, and
/// stops it again (see [`card`]). Says how it went, and saves the hardware
/// report with it.
pub fn start() -> Vec<String> {
    if STARTING.swap(true, SeqCst) {
        return alloc::vec![String::from("It's already being started.")];
    }
    let mut log = Vec::new();
    let found = CARD.lock().clone();
    match found {
        None => log.push(String::from("There's no Intel Wi-Fi card here that Genesis knows the firmware for.")),
        Some((device, chip)) => match read_firmware(&chip.firmware) {
            None => log.push(format!("Its firmware ({}-{NEWEST_API}.ucode) isn't in genesis\\firmware on the boot drive.", chip.firmware)),
            Some((name, bytes)) => match firmware::parse(&bytes) {
                Err(why) => log.push(format!("{name} is there, but {why}.")),
                Ok(parsed) => {
                    log.push(format!("Starting the card with {name}:"));
                    let settings = fs::read(&format!("{FOLDER}/{}.pnvm", chip.firmware)).ok();
                    card::start(&device, &parsed, settings.as_deref(), &mut log);
                }
            },
        },
    }
    *STARTED.lock() = log.clone();
    match crate::report::save() {
        Ok(_) => log.push(String::from("(Saved in the hardware report too.)")),
        Err(why) => log.push(format!("(Couldn't save the hardware report: {why}.)")),
    }
    STARTING.store(false, SeqCst);
    log
}

/// How the last test started from Control Center went, until the
/// desktop takes it (to say so in the island): its last step.
static FINISHED: Mutex<Option<String>> = Mutex::new(None);

/// Runs `start` (the card test `wifi start` runs) in a thread of its own,
/// for Control Center's Wi-Fi tile: one click, and the results are saved in
/// the hardware report. Returns whether it started: not with no card, or
/// one already starting.
pub fn start_in_background() -> bool {
    if CARD.lock().is_none() || STARTING.load(SeqCst) {
        return false;
    }
    fn work(_: usize) {
        let log = start();
        // The furthest numbered step it got to says how it went.
        let step = log.iter().rev().find(|line| line.chars().next().is_some_and(|c| c.is_ascii_digit()));
        *FINISHED.lock() = Some(step.or(log.first()).cloned().unwrap_or_default());
    }
    match crate::scheduler::spawn("wifi test", work, 0) {
        Some(id) => {
            crate::scheduler::detach(id);
            true
        }
        None => false,
    }
}

/// How the last test from Control Center went, once it has.
pub fn take_finished() -> Option<String> {
    FINISHED.lock().take()
}

/// For `memtest`: lays the AX211's firmware out in memory as `wifi start`
/// would (touching no card) and checks it, if the firmware is on the boot
/// drive.
pub fn check_layout() -> Option<bool> {
    let (_, bytes) = read_firmware("iwlwifi-so-a0-gf-a0")?;
    Some(firmware::parse(&bytes).is_ok_and(|parsed| card::check_layout(&parsed)))
}

/// The newest firmware file for `prefix` on the boot drive: its name and
/// contents.
fn read_firmware(prefix: &str) -> Option<(String, Vec<u8>)> {
    (OLDEST_API..=NEWEST_API).rev().find_map(|api| {
        let name = format!("{prefix}-{api}.ucode");
        fs::read(&format!("{FOLDER}/{name}")).ok().map(|bytes| (name, bytes))
    })
}

/// Looks at the Wi-Fi cards among `devices`. Returns a line for the boot
/// log, if there's one.
pub fn init(devices: &[pci::Device]) -> Option<String> {
    let mut report = Vec::new();
    let mut summary = None;
    for device in devices.iter().filter(|d| (d.class, d.subclass) == (0x02, 0x80)) {
        let place = format!("{:02x}:{:02x}.{}", device.bus, device.slot, device.function);
        let Some(name) = chip::name(device.device).filter(|_| device.vendor == 0x8086) else {
            report.push(format!("{place} ({:04x}:{:04x}): a Wi-Fi card Genesis doesn't know", device.vendor, device.device));
            summary = summary.or(Some(String::from("a Wi-Fi card Genesis doesn't know; no driver for it yet")));
            continue;
        };
        let subsystem = (device.read(0x2C) >> 16) as u16;
        report.push(format!("{place} (8086:{:04x}, subsystem {subsystem:04x}): {name}", device.device));
        match registers(device) {
            Some((hw_rev, rf_id)) => {
                report.push(format!("Its registers: chip {hw_rev:#010x}, radio {rf_id:#010x}"));
                match chip::identify(hw_rev, rf_id) {
                    Some(found) => {
                        report.push(format!("Chip: {} MAC, {} radio", found.mac, found.radio));
                        if found.mac_type == 0x37 {
                            report.push(String::from("'wifi start' starts it with its firmware (and stops it again): the first step of a driver."));
                        }
                        *CARD.lock() = Some((*device, found));
                    }
                    None => report.push(String::from("Chip: one Genesis doesn't know the firmware for yet")),
                }
            }
            None => report.push(String::from("Its registers couldn't be read (it has no address for them, or didn't answer)")),
        }
        summary = Some(format!("{name}; no driver for it yet"));
    }
    *REPORT.lock() = report;
    summary
}

/// The Wi-Fi card found, by name, for Control Center (none if there's
/// none).
pub fn card_name() -> Option<&'static str> {
    let card = CARD.lock();
    let (device, _) = card.as_ref()?;
    chip::name(device.device)
}

/// The card's identity registers, read without starting anything.
fn registers(device: &pci::Device) -> Option<(u32, u32)> {
    if device.power_state().is_some_and(|state| state != 0) {
        device.power_on();
    }
    let bar = device.bar(0).filter(|&bar| bar != 0)?;
    // Its memory switched on (not DMA: it isn't to do anything yet).
    let command = device.read(0x04);
    if command & 2 == 0 {
        device.write(0x04, command | 2);
    }
    let registers = memory::map_device_memory(bar, 0x1000)?;
    let read = |offset: u64| unsafe { ((registers + offset) as *const u32).read_volatile() };
    let (hw_rev, rf_id) = (read(CSR_HW_REV), read(CSR_HW_RF_ID));
    (hw_rev != u32::MAX).then_some((hw_rev, rf_id))
}

/// Looks on the boot drive for the firmware `chip` runs (the newest API
/// version first) and its radio settings, and says what they hold. Returns
/// the firmware file's name, or the name of the file wanted.
fn look_for_firmware(chip: &Chip, report: &mut Vec<String>) -> Result<String, String> {
    let prefix = &chip.firmware;
    let wanted = format!("{prefix}-{NEWEST_API}.ucode");
    for api in (OLDEST_API..=NEWEST_API).rev() {
        let name = format!("{prefix}-{api}.ucode");
        let Ok(bytes) = fs::read(&format!("{FOLDER}/{name}")) else { continue };
        match describe_firmware(&name, &bytes) {
            Ok(line) => {
                report.push(line);
                let settings = format!("{prefix}.pnvm");
                match fs::read(&format!("{FOLDER}/{settings}")) {
                    Ok(bytes) => report.push(describe_settings(&settings, &bytes, Some(chip))),
                    Err(_) => report.push(format!("Radio settings: {settings} isn't there; it's needed too")),
                }
                return Ok(name);
            }
            Err(line) => report.push(line),
        }
    }
    report.push(format!(
        "Firmware: not on the boot drive. It would be {wanted} and {prefix}.pnvm (from the linux-firmware collection, intel/iwlwifi), in genesis\\firmware"
    ));
    Err(wanted)
}

/// Lists the firmware on the boot drive, with no card to match it to.
fn on_drive(report: &mut Vec<String>) {
    let Ok(entries) = fs::list(FOLDER) else { return };
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let lower = entry.name.to_ascii_lowercase();
        let (ucode, settings) = (lower.ends_with(".ucode"), lower.ends_with(".pnvm"));
        if !ucode && !settings {
            continue;
        }
        let Ok(bytes) = fs::read(&format!("{FOLDER}/{}", entry.name)) else { continue };
        report.push(match ucode {
            true => describe_firmware(&entry.name, &bytes).unwrap_or_else(|line| line),
            false => describe_settings(&entry.name, &bytes, None),
        });
    }
}

/// A line about the firmware file `name`: Ok if it reads as one.
fn describe_firmware(name: &str, bytes: &[u8]) -> Result<String, String> {
    let found = firmware::parse(bytes).map_err(|why| format!("Firmware: {name} is there, but {why}"))?;
    let version = found.version.map_or(String::new(), |version| format!(", version {version}"));
    let kb = |part: Part| found.part(Image::Runtime, part).0 / 1024;
    let loader = found.iml.map_or(String::new(), |iml| format!(", and its {} KB loader", iml.len() / 1024));
    Ok(format!(
        "Firmware: {name} ({} KB{version}, \"{}\"): {} KB to load: {} KB and {} KB for its two processors, {} KB it fetches as it needs it{loader}",
        bytes.len() / 1024,
        found.description,
        found.size(Image::Runtime) / 1024,
        kb(Part::Lmac),
        kb(Part::Umac),
        kb(Part::Paging),
    ))
}

/// A line about the radio settings file `name`, and whether it has settings
/// for `chip`.
fn describe_settings(name: &str, bytes: &[u8], chip: Option<&Chip>) -> String {
    let blocks = match pnvm::parse(bytes) {
        Ok(blocks) => blocks,
        Err(why) => return format!("Radio settings: {name} is there, but {why}"),
    };
    let version = blocks.iter().find_map(|block| block.version).map_or(String::new(), |version| format!(", version {version:08x}"));
    let fitting = match chip {
        Some(chip) => match blocks.iter().filter(|block| block.fits(chip.mac_type, chip.radio_type)).count() {
            0 => String::from(", none of them for this chip and radio"),
            count => format!(", {count} for this chip and radio (the card says which once it starts)"),
        },
        None => String::new(),
    };
    format!("Radio settings: {name} ({} KB{version}): {} blocks, one per radio module variant{fitting}", bytes.len() / 1024, blocks.len())
}
