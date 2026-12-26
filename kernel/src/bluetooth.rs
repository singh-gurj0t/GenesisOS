//! Bluetooth: the controller started, then run. It's on USB (the USB driver
//! carries its commands, events and data: see `usb`); Intel's
//! (`genesis_bluetooth::intel`) first needs its firmware sent and started
//! and its device configuration given. Then everything above it, from
//! setting it up to finding devices, is `genesis_bluetooth::host`, which
//! this runs on a thread of its own: the controller's events and data go
//! into it, and it says what to send.
//!
//! Nothing is done with Bluetooth until it's turned on (`bluetooth start`).
//! `bluetooth simulate` runs the same on a simulated controller with
//! simulated devices around it, for trying it where there's none (QEMU).
//!
//! The firmware files (`ibt-*.sfi` and `.ddc`) are Intel's, from
//! linux-firmware, read from the boot drive's genesis\firmware folder (as
//! the Wi-Fi card's are). The controller checks Intel's signature on the
//! firmware itself before it runs any of it.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use genesis_bluetooth::devices::{Found, Transport};
use genesis_bluetooth::hci::{self, Assembler, Event};
use genesis_bluetooth::host::{self, Host, Output};
use genesis_bluetooth::intel::{self, VendorEvent};
use genesis_bluetooth::sim::{Packet, Sim};

use crate::sync::Mutex;
use crate::{fs, interrupts, random, scheduler, usb};

/// Where firmware files go on the boot drive.
const FOLDER: &str = "/boot/genesis/firmware";

/// What came from the controller (whole packets), oldest first: events and
/// data in one queue, so data from before a connection was encrypted isn't
/// taken for data from after.
static RECEIVED: Mutex<VecDeque<Packet>> = Mutex::new(VecDeque::new());
/// Pieces of events from the interrupt endpoint, and (in Intel's
/// bootloader) the bulk one; and of data.
static PIECES: Mutex<[Assembler; 3]> = Mutex::new([Assembler::new(), Assembler::new(), Assembler::for_data()]);
/// Whether the bulk endpoint brings events (Intel's bootloader) rather
/// than data.
static BULK_EVENTS: AtomicBool = AtomicBool::new(true);
/// The most packets waiting; advertisements and data, which others nearby
/// can send any number of, only get half of it.
const MOST_WAITING: usize = 1024;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    /// The controller's being started and set up.
    Starting,
    On,
    /// It stopped; why.
    Failed(String),
}

/// What the thread is asked to do.
pub enum Request {
    /// Look for devices around.
    Find,
    Off,
}

/// What Bluetooth is doing, for whoever shows it.
#[derive(Clone)]
pub struct View {
    pub state: State,
    /// Looking for devices.
    pub finding: bool,
    pub around: Vec<Found>,
    /// It's the simulated controller.
    pub simulated: bool,
}

static VIEW: Mutex<View> = Mutex::new(View { state: State::Off, finding: false, around: Vec::new(), simulated: false });
static REQUESTS: Mutex<VecDeque<Request>> = Mutex::new(VecDeque::new());
/// The thread is running.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The controller went.
static GONE: AtomicBool = AtomicBool::new(false);
/// What's happened since Bluetooth was last turned on, step by step.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The most lines of it kept: the first ones (how it started), then the
/// newest.
const LOG_START: usize = 16;
const LOG_LINES: usize = 60;

/// From the USB driver: what came from the controller's interrupt
/// endpoint, or (`bulk`) its bulk one.
pub fn received(bulk: bool, data: &[u8]) {
    if !RUNNING.load(SeqCst) {
        return;
    }
    let which = match (bulk, BULK_EVENTS.load(SeqCst)) {
        (false, _) => 0,
        (true, true) => 1,
        (true, false) => 2,
    };
    let packets = PIECES.lock()[which].add(data);
    let mut queue = RECEIVED.lock();
    for packet in packets {
        let often = which == 2 || matches!(packet.as_slice(), [hci::LE_META, _, hci::LE_ADVERTISING_REPORT, ..]);
        if queue.len() < if often { MOST_WAITING / 2 } else { MOST_WAITING } {
            queue.push_back(if which == 2 { Packet::Data(packet) } else { Packet::Event(packet) });
        }
    }
}

/// From the USB driver: the controller went.
pub fn unplugged() {
    GONE.store(true, SeqCst);
}

fn now_ms() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

pub fn view() -> View {
    VIEW.lock().clone()
}

/// Whether there's a controller Genesis can start (or a simulated one
/// runs).
pub fn present() -> bool {
    VIEW.lock().simulated || usb::bluetooth().is_some_and(|(vendor, ..)| vendor == 0x8087)
}

/// Asks the thread to do something (if Bluetooth is on).
pub fn request(request: Request) {
    if RUNNING.load(SeqCst) {
        REQUESTS.lock().push_back(request);
    }
}

/// Turns Bluetooth on: a thread of its own starts the controller, sets it
/// up and runs it. Returns whether it's on (or turning on).
pub fn turn_on() -> bool {
    start_thread(false)
}

/// The same on a simulated controller, with simulated devices around.
pub fn simulate() -> bool {
    start_thread(true)
}

fn start_thread(simulated: bool) -> bool {
    if !simulated && !present() {
        return false;
    }
    if RUNNING.swap(true, SeqCst) {
        return true;
    }
    REQUESTS.lock().clear();
    LOG.lock().clear();
    *VIEW.lock() = View { state: State::Starting, finding: false, around: Vec::new(), simulated };
    match scheduler::spawn("Bluetooth", run, simulated as usize) {
        Some(id) => {
            scheduler::detach(id);
            true
        }
        None => {
            RUNNING.store(false, SeqCst);
            VIEW.lock().state = State::Off;
            false
        }
    }
}

fn log(line: String) {
    let mut log = LOG.lock();
    if log.len() >= LOG_LINES {
        log.remove(LOG_START);
    }
    log.push(line);
}

/// The thread: starts the controller, then runs the host on it until
/// Bluetooth's turned off or the controller stops.
fn run(simulated: usize) {
    let mut sim = (simulated != 0).then(Sim::demo);
    let end = match run_steps(&mut sim) {
        Ok(()) => State::Off,
        Err(why) => {
            log(format!("Stopped: {why}."));
            State::Failed(why)
        }
    };
    {
        let mut view = VIEW.lock();
        *view = View { state: end, finding: false, around: Vec::new(), simulated: view.simulated && matches!(view.state, State::Failed(_)) };
    }
    RECEIVED.lock().clear();
    RUNNING.store(false, SeqCst);
    save_report();
}

/// Saves the hardware report, all the way onto the drive.
fn save_report() {
    let _ = crate::report::save();
    crate::storage::flush_all();
}

fn run_steps(sim: &mut Option<Sim>) -> Result<(), String> {
    GONE.store(false, SeqCst);
    RECEIVED.lock().clear();
    if sim.is_none() {
        start_controller()?;
    } else {
        log(String::from("A simulated controller, with simulated devices around it."));
    }
    let mut host = Host::new(Box::new(random::secure));
    host.start(now_ms());
    loop {
        if GONE.load(SeqCst) && sim.is_none() {
            return Err(String::from("the controller was unplugged"));
        }
        while let Some(request) = REQUESTS.lock().pop_front() {
            match request {
                Request::Find => host.discover(),
                Request::Off => {
                    log(String::from("Turned off."));
                    // (A reset ends whatever it was doing.)
                    if sim.is_none() {
                        let _ = usb::bluetooth_command(&hci::command(hci::RESET, &[]));
                    }
                    return Ok(());
                }
            }
        }
        let now = now_ms();
        if let Some(sim) = sim {
            sim.tick(now);
        }
        loop {
            let packet = match sim {
                Some(sim) => sim.take(),
                None => RECEIVED.lock().pop_front(),
            };
            match packet {
                Some(Packet::Event(event)) => host.event(&event),
                Some(Packet::Data(data)) => host.data(&data),
                None => break,
            }
            carry(&mut host, sim)?;
        }
        host.tick(now);
        carry(&mut host, sim)?;
        if let host::State::Failed(why) = host.state() {
            return Err(why.clone());
        }
        {
            let mut view = VIEW.lock();
            let started = view.state == State::Starting && *host.state() == host::State::Ready;
            if started {
                view.state = State::On;
            }
            view.finding = host.discovering();
            view.around = host.around();
            if started {
                drop(view);
                save_report();
            }
        }
        scheduler::sleep(4);
    }
}

/// Does what the host wants done.
fn carry(host: &mut Host, sim: &mut Option<Sim>) -> Result<(), String> {
    while let Some(output) = host.output() {
        match output {
            Output::Command(packet) => match sim {
                Some(sim) => sim.command(&packet),
                None => usb::bluetooth_command(&packet).map_err(|why| format!("sending a command: {why}"))?,
            },
            Output::Data(packet) => match sim {
                Some(sim) => sim.data(&packet),
                None => usb::bluetooth_bulk(&packet).map_err(|why| format!("sending data: {why}"))?,
            },
            Output::Log(line) => log(line),
        }
    }
    Ok(())
}

/// Waits up to `ms` for an event `wanted` picks out (and returns what it
/// says), dropping the others but noting vendor events in `vendor`.
fn wait_for<T>(ms: u64, vendor: &mut Vec<VendorEvent>, mut wanted: impl FnMut(&Event) -> Option<T>) -> Option<T> {
    let until = now_ms() + ms;
    loop {
        while let Some(packet) = RECEIVED.lock().pop_front() {
            let Packet::Event(packet) = packet else { continue };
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
        Event::Complete { opcode: done, returned, .. } if *done == opcode => Some(Ok(returned.clone())),
        Event::Status { opcode: done, status, .. } if *done == opcode && *status != 0 => Some(Err(*status)),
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

/// What `bluetooth` says: the controller, what it's doing and what's
/// happened since it was turned on. (No names or addresses of devices:
/// this is in the hardware report too, which people share.)
pub fn status() -> Vec<String> {
    let mut lines = Vec::new();
    match usb::bluetooth() {
        Some((vendor, product, port)) => {
            let maker = if vendor == 0x8087 { "Intel" } else { "made by someone Genesis doesn't know" };
            lines.push(format!("Bluetooth: a controller on USB port {port} ({maker}, {vendor:04x}:{product:04x})."));
        }
        None => lines.push(String::from("Bluetooth: no controller found (Genesis knows USB ones).")),
    }
    let view = view();
    let state = match &view.state {
        State::Off => String::from("off ('bluetooth start' turns it on)"),
        State::Starting => String::from("starting"),
        State::On if view.finding => String::from("on, looking for devices"),
        State::On => String::from("on ('bluetooth find' looks for devices)"),
        State::Failed(why) => format!("stopped: {why}"),
    };
    lines.push(format!("It's {state}.{}", if view.simulated { " The controller is a simulated one." } else { "" }));
    let log = LOG.lock();
    if !log.is_empty() {
        lines.push(String::from("Since it was last turned on:"));
        lines.extend(log.iter().cloned());
    }
    lines
}

/// `bluetooth start`: turns Bluetooth on, waits for it to start, and says
/// how it went.
pub fn start(simulated: bool) -> Vec<String> {
    if !(if simulated { simulate() } else { turn_on() }) {
        return alloc::vec![String::from("There's no Bluetooth controller here that Genesis can start (it knows Intel's, on USB). 'bluetooth simulate' tries it with a simulated one.")];
    }
    let until = now_ms() + 90_000;
    while view().state == State::Starting && now_ms() < until {
        scheduler::sleep(50);
    }
    let mut lines = LOG.lock().clone();
    if view().state == State::On {
        lines.push(String::from("Bluetooth is on. 'bluetooth find' looks for devices."));
    }
    lines
}

/// `bluetooth find`: looks for devices, and lists them.
pub fn find() -> Vec<String> {
    if view().state != State::On {
        return alloc::vec![String::from("Bluetooth is off: 'bluetooth start' turns it on first.")];
    }
    request(Request::Find);
    let until = now_ms() + 60_000;
    scheduler::sleep(300);
    while view().finding && now_ms() < until {
        scheduler::sleep(100);
    }
    let around = view().around;
    if around.is_empty() {
        return alloc::vec![String::from("No devices found. (They have to be on, close, and set to pair.)")];
    }
    around
        .iter()
        .map(|found| {
            let transport = if found.transport == Transport::Classic { "classic" } else { "Low Energy" };
            let signal = found.signal.map_or(String::from("signal not known"), |signal| format!("{signal} dBm"));
            format!("{} - {}, {transport}, {signal}", found.title(), found.kind.name())
        })
        .collect()
}

/// Starts Intel's controller, saying each step in the log.
fn start_controller() -> Result<(), String> {
    let (vendor_id, product, port) = usb::bluetooth().ok_or("there's no Bluetooth controller on USB")?;
    log(format!("1. A controller on USB port {port} ({vendor_id:04x}:{product:04x})."));
    if vendor_id != 0x8087 {
        return Err(String::from("it isn't Intel's, and Genesis only knows how to start Intel's so far"));
    }
    RECEIVED.lock().clear();
    PIECES.lock().iter_mut().for_each(Assembler::clear);
    BULK_EVENTS.store(true, SeqCst);
    let mut vendor = Vec::new();

    // 2. What it is, and which firmware it needs.
    let returned = command(intel::READ_VERSION, &[0xFF], false, &mut vendor)?;
    let version = intel::version(&returned).ok_or_else(|| format!("its version answer didn't read right ({} bytes)", returned.len()))?;
    let (sfi, ddc) = (version.file_name("sfi"), version.file_name("ddc"));
    log(format!(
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
        log(String::from("3. It's running its firmware already (loaded before Genesis started): nothing to send."));
        BULK_EVENTS.store(false, SeqCst);
    } else {
        if !version.supported() {
            return Err(format!("Genesis doesn't know how to start this variant ({:#04x}) yet", version.variant()));
        }
        let file = read_file(&sfi).ok_or_else(|| format!("{sfi} isn't in genesis\\firmware on the boot drive (it's in linux-firmware's intel folder)"))?;
        let download = intel::download(&file, &version).map_err(String::from)?;
        let (number, week, year) = download.build;
        if download.already_loaded(&version) {
            log(format!("3. Its bootloader has this firmware's build already ({number}, week {week} of 20{year:02}): only starting it."));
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
            log(format!(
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
        log(format!("4. Started it at {:#010x}: it said so after {} ms.", download.boot_address, now_ms() - started));
        let returned = command(intel::READ_VERSION, &[0xFF], false, &mut vendor)?;
        if let Some(now) = intel::version(&returned) {
            log(format!("   Now running {} (build {}, type {}).", now.image_name(), now.build_number, now.build_type));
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
                            log(format!("5. Its configuration ({ddc}): {why}."));
                            break;
                        }
                    }
                }
                if sent == commands.len() {
                    log(format!("5. Gave it its configuration ({ddc}, {} records).", commands.len()));
                }
            }
            Err(why) => log(format!("5. Its configuration ({ddc}): {why}.")),
        },
        None => log(format!("5. {ddc} isn't on the boot drive: it works without it.")),
    }

    // 6. What Bluetooth it is (the host asks its address itself; only its
    // maker's half is said, as the report is shared).
    let returned = command(hci::READ_LOCAL_VERSION, &[], false, &mut vendor)?;
    let local = hci::local_version(&returned).ok_or("its version (Read Local Version Information) didn't read right")?;
    let address = command(hci::READ_BD_ADDR, &[], false, &mut vendor).ok().and_then(|r| hci::address(&r));
    log(format!(
        "6. Bluetooth {} (HCI version {}, revision {:#06x}; LMP subversion {:#06x}, maker {}); its address starts {}.",
        hci::version_name(local.hci),
        local.hci,
        local.hci_revision,
        local.lmp_subversion,
        if local.manufacturer == 2 { String::from("Intel") } else { format!("{:#06x}", local.manufacturer) },
        address.as_deref().and_then(|a| a.get(..8)).unwrap_or("(unread)")
    ));
    Ok(())
}
