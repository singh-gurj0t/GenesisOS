//! USB, through xHCI: the USB host controller in every PC of the last
//! decade (and QEMU's `qemu-xhci`). It finds keyboards and mice and reads
//! their "boot protocol" reports, which every one supports; USB sticks and
//! drives ("mass storage"), which take SCSI commands wrapped in bulk
//! transfers ("bulk-only transport"); hubs, whose ports it looks after much
//! as the controller does its own; and phones sharing their connection (USB
//! tethering), over RNDIS (as Android phones speak it) or CDC Ethernet,
//! whose frames it passes to and from the network (see `net::Link`); and
//! Bluetooth controllers, whose commands, events and data it carries for
//! `bluetooth`.
//!
//! The controller works from rings of 16-byte "TRBs" in memory: we put
//! commands on the command ring and transfers on each endpoint's transfer
//! ring, ring a doorbell, and it posts what happened on the event ring. A
//! thread polls the event ring every few milliseconds, which also notices
//! devices being plugged in and out.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering, fence};

use crate::bell::Bell;
use crate::block::{self, BlockDevice, SECTOR_SIZE};
use crate::net::Link;
use crate::sync::Mutex;
use crate::{apic, console, fs, interrupts, keyboard, memory, mouse, net, pci, scheduler, storage};

// Capability, operational and runtime registers.
const CAPLENGTH: u64 = 0x00;
const HCSPARAMS1: u64 = 0x04;
const HCSPARAMS2: u64 = 0x08;
const HCCPARAMS1: u64 = 0x10;
const DBOFF: u64 = 0x14;
const RTSOFF: u64 = 0x18;
const USBCMD: u64 = 0x00;
const USBSTS: u64 = 0x04;
const CRCR: u64 = 0x18;
const DCBAAP: u64 = 0x30;
const CONFIG: u64 = 0x38;
const PORTS: u64 = 0x400;
const IMAN: u64 = 0x20;
const IMOD: u64 = 0x24;
const ERSTSZ: u64 = 0x28;
const ERSTBA: u64 = 0x30;
const ERDP: u64 = 0x38;

// PORTSC bits.
const CONNECTED: u32 = 1 << 0;
const ENABLED: u32 = 1 << 1;
const RESET: u32 = 1 << 4;
const RESET_CHANGE: u32 = 1 << 21;

// Hub port features.
const PORT_RESET: u8 = 4;
const PORT_POWER: u8 = 8;
/// The bits that keep their value when PORTSC is written back.
const PORT_KEEP: u32 = 0x0E00_C3E0;
const PORT_CHANGES: u32 = 0x00FE_0000;

// TRB types.
const NORMAL: u32 = 1;
/// TRB control bits: an event if a short packet ends the transfer here
/// (ISP), more TRBs of the same transfer follow (chain), an event when
/// it's done (IOC).
const SHORT_EVENT: u32 = 1 << 2;
const CHAIN: u32 = 1 << 4;
const COMPLETION_EVENT: u32 = 1 << 5;
const SETUP: u32 = 2;
const DATA: u32 = 3;
const STATUS: u32 = 4;
const LINK: u32 = 6;
const ENABLE_SLOT: u32 = 9;
const DISABLE_SLOT: u32 = 10;
const ADDRESS_DEVICE: u32 = 11;
const CONFIGURE_ENDPOINT: u32 = 12;
const EVALUATE_CONTEXT: u32 = 13;
const TRANSFER_EVENT: u32 = 32;
const COMMAND_COMPLETION: u32 = 33;
const PORT_STATUS_CHANGE: u32 = 34;
const SUCCESS: u32 = 1;
const SHORT_PACKET: u32 = 13;

/// Why a device isn't used when it's something other than a keyboard,
/// mouse or drive (a camera, say). That's not worth a warning.
const UNSUPPORTED: &str = "it isn't a keyboard, mouse, drive or phone sharing its connection";

/// TRBs in each ring (one page, the last a link back to the start).
const RING: usize = 64;

/// A ring we write TRBs into.
struct Ring {
    base: u64,
    next: usize,
    cycle: bool,
}

impl Ring {
    fn new() -> Option<Ring> {
        let base = memory::allocate_zeroed_frame()?;
        // The last TRB links back to the first, flipping the cycle bit.
        let link = memory::phys_to_virt(base) + (RING as u64 - 1) * 16;
        unsafe {
            (link as *mut u64).write_volatile(base);
            ((link + 12) as *mut u32).write_volatile(LINK << 10 | 1 << 1);
        }
        Some(Ring { base, next: 0, cycle: true })
    }

    /// Adds a TRB; returns its physical address.
    fn push(&mut self, parameter: u64, status: u32, control: u32) -> u64 {
        let address = self.base + self.next as u64 * 16;
        let slot = memory::phys_to_virt(address);
        unsafe {
            (slot as *mut u64).write_volatile(parameter);
            ((slot + 8) as *mut u32).write_volatile(status);
            fence(Ordering::SeqCst);
            ((slot + 12) as *mut u32).write_volatile(control | self.cycle as u32);
        }
        self.next += 1;
        if self.next == RING - 1 {
            // Hand the link TRB over too, and go round. In the middle of a
            // chain of TRBs (one transfer), it's part of the chain too.
            let link = memory::phys_to_virt(self.base + (RING as u64 - 1) * 16) + 12;
            unsafe { (link as *mut u32).write_volatile(LINK << 10 | (control & CHAIN) | 1 << 1 | self.cycle as u32) };
            self.next = 0;
            self.cycle = !self.cycle;
        }
        address
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Keyboard,
    Mouse,
}

/// A keyboard or mouse being read.
struct Device {
    slot: u8,
    place: Place,
    kind: Kind,
    /// The interrupt endpoint's context index, and its ring.
    endpoint: u8,
    ring: Ring,
    /// A keyboard's keys.
    keys: Keys,
    /// Reports received so far.
    reports: u64,
}

/// A USB stick or drive.
struct Drive {
    /// Stays the same while it's plugged in; the disk asks for it by this.
    id: u32,
    slot: u8,
    place: Place,
    /// The bulk endpoints' context indexes, and their rings.
    in_endpoint: u8,
    out_endpoint: u8,
    in_ring: Ring,
    out_ring: Ring,
    /// A page for the command and status wrappers, and a run of pages for
    /// data: the most one READ(10) or WRITE(10) moves.
    wrappers: u64,
    data: u64,
    data_pages: u64,
    max_transfer: usize,
    /// The bulk endpoints' packet sizes.
    in_packet: u32,
    out_packet: u32,
    tag: u32,
}

impl Drive {
    /// Gives back its memory, once the controller no longer uses it (its
    /// slot is disabled).
    fn free(self) {
        memory::free_frame(self.in_ring.base);
        memory::free_frame(self.out_ring.base);
        memory::free_frame(self.wrappers);
        memory::free_contiguous(self.data, self.data_pages);
    }
}

/// The most one READ(10) or WRITE(10) asks of a drive: 240 sectors
/// (120 KiB) up to high speed, as Linux asks (some drives fail more), and
/// 256 KiB at SuperSpeed. Each command costs three transfers and a wait
/// whatever it carries, so this is what makes a drive fast: a page a time
/// read a stick at a few MB/s.
const HIGH_SPEED_TRANSFER: usize = 240 * SECTOR_SIZE;
const SUPER_SPEED_TRANSFER: usize = 256 * 1024;

/// A network device: a phone sharing its connection (USB tethering).
struct NetDevice {
    slot: u8,
    place: Place,
    /// RNDIS (frames each in a small header), or CDC Ethernet (bare).
    rndis: bool,
    in_endpoint: u8,
    out_endpoint: u8,
    in_ring: Ring,
    out_ring: Ring,
    /// The bulk out endpoint's packet size: a transfer that's a whole
    /// number of them needs marking as ended.
    out_packet: u32,
    /// The page frames are sent from.
    send_page: u64,
    link: Arc<Link>,
    /// Frames moved each way so far.
    frames_in: u64,
    frames_out: u64,
}

/// A Bluetooth controller (class E0, subclass 1, protocol 1): HCI commands
/// go to it as class requests on endpoint 0, events come from its
/// interrupt endpoint, and data on its bulk endpoints (in Intel's
/// bootloader, its firmware goes out and events come back on them too).
struct Bluetooth {
    slot: u8,
    place: Place,
    vendor: u16,
    product: u16,
    /// Endpoint 0, for commands (taken out while one is under way).
    ep0: Option<Ring>,
    /// A page commands' bytes go out from.
    page: u64,
    event_endpoint: u8,
    event_ring: Ring,
    in_endpoint: u8,
    in_ring: Ring,
    out_endpoint: u8,
    out_ring: Ring,
    /// A page data goes out from.
    out_page: u64,
}

/// Pieces of events in flight from a Bluetooth controller's interrupt
/// endpoint (each a packet, at most 64 bytes), and transfers from its bulk
/// one (1 KiB each, in a page).
const BLUETOOTH_EVENT_PIECES: u64 = 8;
const BLUETOOTH_BULK_PIECES: u64 = 4;

/// Pages a network device's frames arrive in, each waiting on a transfer.
const NET_RECEIVE_PAGES: u64 = 4;
/// The most frames sent from one round of the USB thread.
const NET_SEND_PER_ROUND: usize = 32;

// RNDIS messages (Microsoft's Remote NDIS, which Android phones speak).
const RNDIS_PACKET: u32 = 0x0000_0001;
const RNDIS_INITIALIZE: u32 = 0x0000_0002;
const RNDIS_QUERY: u32 = 0x0000_0004;
const RNDIS_SET: u32 = 0x0000_0005;
const RNDIS_COMPLETE: u32 = 0x8000_0000;
/// The phone's address for our side of the link.
const OID_PERMANENT_ADDRESS: u32 = 0x0101_0101;
/// Which frames to pass on: ours, broadcasts and multicasts.
const OID_PACKET_FILTER: u32 = 0x0001_010E;
const PACKET_FILTER: u32 = 0x1 | 0x2 | 0x8;
/// An RNDIS data message's header, before the frame.
const RNDIS_HEADER: usize = 44;

/// Where a device is: the controller's port its chain of hubs starts
/// from, and then the hub port at each tier (the "route string", four bits
/// a tier, the first tier lowest).
#[derive(Clone, Copy)]
struct Place {
    root: u8,
    route: u32,
    /// 1 full, 2 low, 3 high, 4 and up SuperSpeed.
    speed: u32,
    /// For a low or full speed device behind a high speed hub: the slot and
    /// port of the hub whose "transaction translator" talks to it.
    tt: Option<(u8, u8)>,
}

impl Place {
    fn root(port: u8, speed: u32) -> Place {
        Place { root: port, route: 0, speed, tt: None }
    }

    /// How many hubs it's behind.
    fn depth(&self) -> u32 {
        (0..5).take_while(|tier| (self.route >> (4 * tier)) & 0xF != 0).count() as u32
    }

    /// Port `port` of the hub here (its speed is found out later).
    fn child(&self, port: u8) -> Place {
        Place { root: self.root, route: self.route | (port as u32 & 0xF) << (4 * self.depth()), speed: 0, tt: None }
    }

    fn same(&self, other: &Place) -> bool {
        self.root == other.root && self.route == other.route
    }

    /// Whether it's somewhere behind the hub at `hub`.
    fn behind(&self, hub: &Place) -> bool {
        let depth = hub.depth();
        self.root == hub.root && self.depth() > depth && self.route & ((1 << (4 * depth)) - 1) == hub.route
    }

    /// The controller's port, then each hub port on the way.
    fn path(&self) -> Vec<u8> {
        let mut path = alloc::vec![self.root];
        path.extend((0..self.depth()).map(|tier| ((self.route >> (4 * tier)) & 0xF) as u8));
        path
    }

    /// Such as "3", or "3.2" for port 2 of a hub on port 3.
    fn name(&self) -> String {
        self.path().iter().map(|port| format!("{port}")).collect::<Vec<_>>().join(".")
    }
}

/// A USB hub.
struct Hub {
    slot: u8,
    place: Place,
    ports: u8,
    superspeed: bool,
    /// Endpoint 0, for requests (taken out while one is under way).
    ep0: Option<Ring>,
    /// The interrupt endpoint that says which ports changed, and its ring.
    endpoint: u8,
    ring: Ring,
    /// A page: requests' data at the start, the bitmap of changed ports at
    /// `CHANGED`.
    buffer: u64,
}

const CHANGED: u64 = 2048;

fn speed_name(speed: u32) -> &'static str {
    match speed {
        1 => "full speed",
        2 => "low speed",
        3 => "high speed",
        _ => "SuperSpeed",
    }
}


static NEXT_DRIVE: AtomicU32 = AtomicU32::new(1);
/// The vendor of the Bluetooth controller plugged in (0: none), for asking
/// without waiting for a drive that's being read.
static BLUETOOTH_VENDOR: AtomicU32 = AtomicU32::new(0);
/// Each drive's id, and the disk it became (such as "usb0").
static DRIVE_NAMES: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

/// How Genesis hears from the controllers, for `usb`.
pub fn attention() -> String {
    let controllers = CONTROLLERS.lock();
    let interrupting = controllers.iter().filter(|controller| controller.interrupts).count();
    let looked_at = controllers.iter().map(Controller::patience).min().unwrap_or(0);
    drop(controllers);
    format!("Controllers that interrupt when there's news: {interrupting} ({} times so far). Looked at every {looked_at} ms besides.", INTERRUPTS.load(Ordering::Relaxed))
}

/// What's plugged into each USB port, in words; `None` if there's no USB
/// controller.
pub fn describe() -> Option<Vec<String>> {
    let names = DRIVE_NAMES.lock().clone();
    let controllers = CONTROLLERS.lock();
    if controllers.is_empty() {
        return None;
    }
    let line = |place: &Place, what: String| (place.path(), format!("Port {} ({}): {what}", place.name(), speed_name(place.speed)));
    let mut found = Vec::new();
    for controller in controllers.iter() {
        for device in &controller.devices {
            let kind = if device.kind == Kind::Keyboard { "keyboard" } else { "mouse" };
            found.push(line(&device.place, format!("{kind}, {} reports so far", device.reports)));
        }
        for drive in &controller.drives {
            let what = match names.iter().find(|(id, _)| *id == drive.id) {
                Some((_, name)) => format!("drive {name}"),
                None => String::from("drive, being set up"),
            };
            found.push(line(&drive.place, what));
        }
        for hub in &controller.hubs {
            found.push(line(&hub.place, format!("hub with {} ports", hub.ports)));
        }
        for phone in &controller.nets {
            let kind = if phone.rndis { "RNDIS" } else { "CDC Ethernet" };
            found.push(line(&phone.place, format!("network ({kind}): {} frames in, {} out", phone.frames_in, phone.frames_out)));
        }
        for radio in &controller.bluetooth {
            found.push(line(&radio.place, format!("Bluetooth ({:04x}:{:04x}): see 'bluetooth'", radio.vendor, radio.product)));
        }
        for (place, why) in &controller.unused {
            found.push(line(place, format!("not used: {why}")));
        }
        // Anything on the controller's own ports that isn't any of those.
        for port in 1..=controller.ports {
            let status = read32(controller.port(port));
            if status & CONNECTED != 0 && !found.iter().any(|(path, _)| *path == [port]) {
                found.push(line(&Place::root(port, (status >> 10) & 0xF), String::from("being set up")));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Some(found.into_iter().map(|(_, line)| line).collect())
}

struct Controller {
    operational: u64,
    runtime: u64,
    doorbells: u64,
    ports: u8,
    /// Context entries are 32 or 64 bytes.
    context: u64,
    dcbaa: u64,
    commands: Ring,
    events: u64,
    /// It interrupts when there are some (or it's looked at now and then).
    interrupts: bool,
    event_next: usize,
    event_cycle: bool,
    devices: Vec<Device>,
    drives: Vec<Drive>,
    hubs: Vec<Hub>,
    nets: Vec<NetDevice>,
    bluetooth: Vec<Bluetooth>,
    /// Phones plugged in since the USB thread last looked, for it to give
    /// the network (outside the controllers' lock).
    net_plugged: Vec<Arc<Link>>,
    /// Drives plugged in or out since the USB thread last looked, for it to
    /// add or take away as disks (outside the controllers' lock, since
    /// mounting a drive reads it).
    plugged: Vec<(u32, String, u64)>,
    unplugged: Vec<u32>,
    /// Events that came while waiting for something else.
    deferred: Vec<[u32; 4]>,
    /// Ports whose device isn't used (unsupported, or it didn't work), and
    /// why, until it's unplugged.
    unused: Vec<(Place, &'static str)>,
}

static CONTROLLERS: Mutex<Vec<Controller>> = Mutex::new(Vec::new());
/// Rung for the thread when a controller has something to say, or there's a
/// frame for a phone.
pub static BELL: Bell = Bell::new();
/// How many times the controllers have interrupted.
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);

/// A controller interrupted (called with interrupts off): the thread looks
/// what it has to say.
pub fn interrupted() {
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    BELL.ring();
}


fn read32(address: u64) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn write32(address: u64, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}
fn write64(address: u64, value: u64) {
    write32(address, value as u32);
    write32(address + 4, (value >> 32) as u32);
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

/// Finds the xHCI controllers, takes them over from the firmware, and
/// starts reading keyboards and mice. Drives found are added as disks (to
/// be mounted with the rest). Returns what was found, for the log.
pub fn init(devices: &[pci::Device]) -> Vec<String> {
    let mut found = Vec::new();
    let mut controllers = Vec::new();
    for device in devices.iter().filter(|d| (d.class, d.subclass, d.interface) == (0x0C, 0x03, 0x30)) {
        if let Some(mut controller) = Controller::init(device) {
            controller.scan_ports();
            let keyboards = controller.devices.iter().filter(|d| d.kind == Kind::Keyboard).count();
            let mice = controller.devices.len() - keyboards;
            let drives = controller.drives.len();
            let hubs = match controller.hubs.len() {
                0 => String::new(),
                hubs => format!(", {hubs} hub(s)"),
            };
            found.push(format!("{} ports; {keyboards} keyboard(s), {mice} mouse/mice, {drives} drive(s){hubs}", controller.ports));
            controllers.push(controller);
        }
    }
    if !controllers.is_empty() {
        let plugged: Vec<_> = controllers.iter_mut().flat_map(|c| core::mem::take(&mut c.plugged)).collect();
        *CONTROLLERS.lock() = controllers;
        for (id, name, sectors) in plugged {
            add_disk(id, name, sectors);
        }
        if let Some(thread) = scheduler::spawn("usb", run, 0) {
            scheduler::detach(thread);
        }
    }
    found
}

fn run(_: usize) {
    loop {
        let (plugged, unplugged, phones, patience) = {
            let mut controllers = CONTROLLERS.lock();
            let mut plugged = Vec::new();
            let mut unplugged = Vec::new();
            let mut phones = Vec::new();
            for controller in controllers.iter_mut() {
                controller.poll();
                plugged.append(&mut controller.plugged);
                unplugged.append(&mut controller.unplugged);
                phones.append(&mut controller.net_plugged);
            }
            (plugged, unplugged, phones, controllers.iter().map(Controller::patience).min().unwrap_or(1000))
        };
        for link in phones {
            console::ok(format_args!("{}", net::attach_link(link)));
        }
        // Drives come and go outside the lock: mounting one reads it.
        for (id, name, sectors) in plugged {
            let disk = add_disk(id, name, sectors);
            for folder in fs::mount_disk(&disk) {
                console::ok(format_args!("USB drive {} plugged in: it's at /{folder}", disk.name));
            }
        }
        for id in unplugged {
            let name = {
                let mut names = DRIVE_NAMES.lock();
                names.iter().position(|(d, _)| *d == id).map(|i| names.remove(i).1)
            };
            if let Some(name) = name {
                fs::unmount_disk(&name);
                storage::remove_disk(&name);
                console::notice(console::YELLOW, format_args!("USB drive {name} was unplugged.\n"));
            }
        }
        BELL.wait(patience);
    }
}

/// Makes a drive a disk ("usb0", ...).
fn add_disk(id: u32, model: String, sectors: u64) -> Arc<storage::Disk> {
    let disk = storage::add_disk("usb", model, Arc::new(UsbDisk { id, sectors }));
    DRIVE_NAMES.lock().push((id, disk.name.clone()));
    disk
}

/// A USB drive, as a disk.
struct UsbDisk {
    id: u32,
    sectors: u64,
}

impl UsbDisk {
    /// Runs `f` on the drive, wherever it is now.
    fn with<R>(&self, f: impl FnOnce(&mut Controller, usize) -> block::Result<R>) -> block::Result<R> {
        let mut controllers = CONTROLLERS.lock();
        for controller in controllers.iter_mut() {
            if let Some(index) = controller.drives.iter().position(|d| d.id == self.id) {
                return f(controller, index);
            }
        }
        Err("the USB drive was unplugged")
    }
}

impl BlockDevice for UsbDisk {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> block::Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        self.with(|controller, index| {
            let most = controller.drives[index].max_transfer;
            for (i, chunk) in buffer.chunks_mut(most).enumerate() {
                let at = lba + (i * most / SECTOR_SIZE) as u64;
                controller.scsi(index, &read_write(0x28, at, chunk.len()), true, chunk.len() as u32).ok_or("the USB drive couldn't read that")?;
                let data = memory::phys_to_virt(controller.drives[index].data) as *const u8;
                unsafe { core::ptr::copy_nonoverlapping(data, chunk.as_mut_ptr(), chunk.len()) };
            }
            Ok(())
        })
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> block::Result<()> {
        block::check_range(lba, buffer.len(), self.sectors)?;
        self.with(|controller, index| {
            let most = controller.drives[index].max_transfer;
            for (i, chunk) in buffer.chunks(most).enumerate() {
                let at = lba + (i * most / SECTOR_SIZE) as u64;
                let data = memory::phys_to_virt(controller.drives[index].data) as *mut u8;
                unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), data, chunk.len()) };
                controller.scsi(index, &read_write(0x2A, at, chunk.len()), false, chunk.len() as u32).ok_or("the USB drive couldn't write that")?;
            }
            Ok(())
        })
    }

    fn flush(&self) -> block::Result<()> {
        // SYNCHRONIZE CACHE(10). Drives without a cache may refuse it: so
        // it's asked what was wrong (REQUEST SENSE). Its medium, or its own
        // hardware: then what was written may be lost.
        self.with(|controller, index| {
            if controller.scsi(index, &[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], false, 0).is_some() {
                return Ok(());
            }
            let failed = Err("the USB drive couldn't store what was written to it");
            if controller.scsi(index, &[0x03, 0, 0, 0, 18, 0], true, 18).is_none() {
                return failed;
            }
            let sense = unsafe { (memory::phys_to_virt(controller.drives[index].data + 2) as *const u8).read_volatile() };
            if matches!(sense & 0xF, 0x3 | 0x4) { failed } else { Ok(()) }
        })
    }
}

/// A READ(10) or WRITE(10) command for `bytes` from sector `lba`.
fn read_write(operation: u8, lba: u64, bytes: usize) -> [u8; 10] {
    let lba = (lba as u32).to_be_bytes();
    let count = ((bytes / SECTOR_SIZE) as u16).to_be_bytes();
    [operation, 0, lba[0], lba[1], lba[2], lba[3], 0, count[0], count[1], 0]
}

impl Controller {
    fn init(device: &pci::Device) -> Option<Controller> {
        let registers = device.bar(0)?;
        device.enable_memory_and_dma();
        let base = memory::map_device_memory(registers, 0x10000)?;
        let operational = base + (read32(base + CAPLENGTH) & 0xFF) as u64;
        let runtime = base + (read32(base + RTSOFF) & !0x1F) as u64;
        let doorbells = base + (read32(base + DBOFF) & !0x3) as u64;
        let parameters = read32(base + HCSPARAMS1);
        let (max_slots, ports) = ((parameters & 0xFF) as u8, (parameters >> 24) as u8);
        let capabilities = read32(base + HCCPARAMS1);
        let context = if capabilities & (1 << 2) != 0 { 64 } else { 32 };

        take_from_firmware(base, capabilities);
        // Stop and reset it.
        write32(operational + USBCMD, read32(operational + USBCMD) & !1);
        wait(50, || read32(operational + USBSTS) & 1 != 0);
        write32(operational + USBCMD, 1 << 1);
        if !wait(1000, || read32(operational + USBCMD) & (1 << 1) == 0 && read32(operational + USBSTS) & (1 << 11) == 0) {
            return None;
        }

        // The device context table, with scratchpad pages if it wants some.
        let dcbaa = memory::allocate_zeroed_frame()?;
        let params2 = read32(base + HCSPARAMS2);
        let scratchpads = ((params2 >> 21) & 0x1F) << 5 | (params2 >> 27) & 0x1F;
        if scratchpads > 0 {
            let array = memory::allocate_zeroed_frame()?;
            for i in 0..scratchpads.min(512) as u64 {
                let page = memory::allocate_zeroed_frame()?;
                unsafe { ((memory::phys_to_virt(array) + i * 8) as *mut u64).write_volatile(page) };
            }
            unsafe { (memory::phys_to_virt(dcbaa) as *mut u64).write_volatile(array) };
        }
        write32(operational + CONFIG, max_slots as u32);
        write64(operational + DCBAAP, dcbaa);
        let commands = Ring::new()?;
        write64(operational + CRCR, commands.base | 1);

        // One event ring segment, described by a one-entry table.
        let events = memory::allocate_zeroed_frame()?;
        let table = memory::allocate_zeroed_frame()?;
        unsafe {
            (memory::phys_to_virt(table) as *mut u64).write_volatile(events);
            ((memory::phys_to_virt(table) + 8) as *mut u32).write_volatile(RING as u32);
        }
        write32(runtime + ERSTSZ, 1);
        write64(runtime + ERDP, events);
        write64(runtime + ERSTBA, table);
        write32(runtime + IMAN, 0); // (see `take_interrupts`)

        write32(operational + USBCMD, 1);
        if !wait(100, || read32(operational + USBSTS) & 1 == 0) {
            return None;
        }
        let mut controller = Controller {
            operational,
            runtime,
            doorbells,
            ports,
            context,
            dcbaa,
            commands,
            events,
            interrupts: false,
            event_next: 0,
            event_cycle: true,
            devices: Vec::new(),
            drives: Vec::new(),
            hubs: Vec::new(),
            nets: Vec::new(),
            bluetooth: Vec::new(),
            net_plugged: Vec::new(),
            plugged: Vec::new(),
            unplugged: Vec::new(),
            deferred: Vec::new(),
            unused: Vec::new(),
        };
        controller.take_interrupts(device);
        Some(controller)
    }

    /// Has the controller interrupt when it has something to say, and tries
    /// that out: if nothing comes, it's looked at every few milliseconds, as
    /// if it couldn't.
    fn take_interrupts(&mut self, device: &pci::Device) {
        /// At most one interrupt a millisecond (in steps of 250 ns).
        const APART: u32 = 4000;
        /// A command that does nothing but complete.
        const NO_OP: u32 = 23 << 10;
        let Some(address) = apic::message_address(apic::local_apic_id()) else { return };
        let Some(before) = device.interrupt_by_message(address, interrupts::USB_VECTOR as u16) else { return };
        write32(self.runtime + IMOD, APART);
        write32(self.runtime + IMAN, 1 | 1 << 1);
        write32(self.operational + USBCMD, read32(self.operational + USBCMD) | 1 << 2);
        self.heard();
        let so_far = INTERRUPTS.load(Ordering::Relaxed);
        let done = self.command(0, 0, NO_OP).is_some();
        self.interrupts = done && wait(20, || INTERRUPTS.load(Ordering::Relaxed) != so_far);
        if !self.interrupts {
            write32(self.operational + USBCMD, read32(self.operational + USBCMD) & !(1 << 2));
            write32(self.runtime + IMAN, 1);
            device.interrupt_as_before(&before);
        }
    }

    /// Lets the controller interrupt again: it doesn't after one until it's
    /// told. (If there's something it hasn't been asked for, it does at once.)
    fn heard(&self) {
        write32(self.operational + USBSTS, 1 << 3);
        write64(self.runtime + ERDP, (self.events + self.event_next as u64 * 16) | 1 << 3);
    }

    fn port(&self, port: u8) -> u64 {
        self.operational + PORTS + (port as u64 - 1) * 0x10
    }

    /// The next event the controller posted, if any.
    fn next_event(&mut self) -> Option<[u32; 4]> {
        let slot = memory::phys_to_virt(self.events) + self.event_next as u64 * 16;
        let control = read32(slot + 12);
        if (control & 1 != 0) != self.event_cycle {
            return None;
        }
        let event = [read32(slot), read32(slot + 4), read32(slot + 8), control];
        self.event_next += 1;
        if self.event_next == RING {
            self.event_next = 0;
            self.event_cycle = !self.event_cycle;
        }
        // Tell it how far we've read (and clear "event handler busy": if it
        // interrupts, once all are taken, in `heard`, as it would for the
        // next one at once).
        write64(self.runtime + ERDP, (self.events + self.event_next as u64 * 16) | (!self.interrupts as u64) << 3);
        Some(event)
    }

    /// Waits a second for an event that `wanted` accepts, keeping the others
    /// for later.
    fn wait_event(&mut self, wanted: impl Fn(&[u32; 4]) -> bool) -> Option<[u32; 4]> {
        self.wait_event_for(1, wanted)
    }

    /// The same, for as many seconds: but no longer than one if something
    /// is plugged in or pulled out meanwhile, which may be what's waited for.
    fn wait_event_for(&mut self, seconds: u64, wanted: impl Fn(&[u32; 4]) -> bool) -> Option<[u32; 4]> {
        let started = interrupts::ticks();
        loop {
            // (Looked at before the event, not after: this core may not have
            // run for a while in between, in a virtual machine.)
            let waited = interrupts::ticks() - started;
            let changed = || self.deferred.iter().any(|event| (event[3] >> 10) & 0x3F == PORT_STATUS_CHANGE);
            let out_of_time = waited >= seconds * interrupts::TIMER_HZ || waited >= interrupts::TIMER_HZ && changed();
            match self.next_event() {
                Some(event) if wanted(&event) => return Some(event),
                Some(event) => {
                    self.deferred.push(event);
                    BELL.ring(); // the thread's to see to it
                }
                None if out_of_time => return None,
                None => core::hint::spin_loop(),
            }
        }
    }

    /// Runs a command; returns the completion event if it succeeded.
    fn command(&mut self, parameter: u64, status: u32, control: u32) -> Option<[u32; 4]> {
        let address = self.commands.push(parameter, status, control);
        write32(self.doorbells, 0);
        let event = self.wait_event(|e| (e[3] >> 10) & 0x3F == COMMAND_COMPLETION && (e[0] as u64 | (e[1] as u64) << 32) == address)?;
        (event[2] >> 24 == SUCCESS).then_some(event)
    }

    /// A control transfer on a device's endpoint 0. `buffer` is a page.
    fn control(&mut self, slot: u8, ring: &mut Ring, setup: [u8; 8], buffer: u64) -> Option<()> {
        let length = u16::from_le_bytes([setup[6], setup[7]]) as u32;
        let device_to_host = setup[0] & 0x80 != 0;
        let transfer_type = match (length, device_to_host) {
            (0, _) => 0,
            (_, true) => 3,
            (_, false) => 2,
        };
        ring.push(u64::from_le_bytes(setup), 8, SETUP << 10 | 1 << 6 | transfer_type << 16);
        if length > 0 {
            ring.push(buffer, length, DATA << 10 | (device_to_host as u32) << 16);
        }
        let status_in = length == 0 || !device_to_host;
        let last = ring.push(0, 0, STATUS << 10 | 1 << 5 | (status_in as u32) << 16);
        write32(self.doorbells + slot as u64 * 4, 1);
        let event = self.wait_event(|e| (e[3] >> 10) & 0x3F == TRANSFER_EVENT && (e[3] >> 24) as u8 == slot && (e[0] as u64 | (e[1] as u64) << 32) == last)?;
        matches!(event[2] >> 24, SUCCESS | SHORT_PACKET).then_some(())
    }

    /// Looks at every port for devices.
    fn scan_ports(&mut self) {
        for port in 1..=self.ports {
            if read32(self.port(port)) & CONNECTED != 0 {
                self.attach(port);
            }
        }
    }

    /// Resets the device on `port`, gives it an address, and sets it up if
    /// it's a keyboard, mouse or drive. Says so if that didn't work.
    fn attach(&mut self, port: u8) {
        let mut place = Place::root(port, 0);
        if self.known(&place) {
            return;
        }
        let register = self.port(port);
        let status = read32(register);
        // USB 3 ports enable themselves; older devices need a reset.
        if status & ENABLED == 0 {
            write32(register, (status & PORT_KEEP) | RESET);
            wait(200, || read32(register) & RESET_CHANGE != 0);
            write32(register, (read32(register) & PORT_KEEP) | (read32(register) & PORT_CHANGES));
            scheduler::sleep(20);
        }
        let status = read32(register);
        place.speed = (status >> 10) & 0xF;
        let result = if status & ENABLED == 0 { Err("its port didn't switch on") } else { self.address(place) };
        self.settle(place, result);
    }

    /// Whether the device at `place` is set up already (or was turned down).
    fn known(&self, place: &Place) -> bool {
        self.devices.iter().any(|d| d.place.same(place))
            || self.drives.iter().any(|d| d.place.same(place))
            || self.hubs.iter().any(|h| h.place.same(place))
            || self.nets.iter().any(|n| n.place.same(place))
            || self.bluetooth.iter().any(|b| b.place.same(place))
            || self.unused.iter().any(|u| u.0.same(place))
    }

    /// Gives the device at `place` (its port reset and enabled) a slot,
    /// and sets it up.
    fn address(&mut self, place: Place) -> Result<(), &'static str> {
        let enabled = self.command(0, 0, ENABLE_SLOT << 10).ok_or("there was no device slot free")?;
        let slot = (enabled[3] >> 24) as u8;
        let result = self.set_up(slot, place);
        if result.is_err() {
            self.command(0, 0, DISABLE_SLOT << 10 | (slot as u32) << 24);
        }
        result
    }

    /// Remembers a device that couldn't be used, so it isn't tried again
    /// until it's unplugged, and says why.
    fn settle(&mut self, place: Place, result: Result<(), &'static str>) {
        if let Err(why) = result {
            self.unused.push((place, why));
            if why != UNSUPPORTED {
                console::warn(format_args!("The USB device on port {} couldn't be used: {why}", place.name()));
            }
        }
    }

    /// Fills in the slot context of the input context at `input`, for a
    /// device at `place` whose last endpoint context is `entries`. A hub
    /// also gives its number of ports and its translator's think time.
    fn slot_context(&self, input: u64, place: &Place, entries: u32, hub: Option<(u8, u32)>) {
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        let (ports, think) = hub.unwrap_or((0, 0));
        let (tt_slot, tt_port) = place.tt.unwrap_or((0, 0));
        put(c, place.route | place.speed << 20 | (hub.is_some() as u32) << 26 | entries << 27);
        put(c + 4, (place.root as u32) << 16 | (ports as u32) << 24);
        put(c + 8, tt_slot as u32 | (tt_port as u32) << 8 | think << 16);
    }

    /// Gives the device in `slot` an address, reads what it is, and starts
    /// reading it if it's a keyboard or mouse, or sets it up as a drive or
    /// hub.
    fn set_up(&mut self, slot: u8, place: Place) -> Result<(), &'static str> {
        const MEMORY: &str = "there wasn't the memory for it";
        let speed = place.speed;
        let device = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
        unsafe { ((memory::phys_to_virt(self.dcbaa) + slot as u64 * 8) as *mut u64).write_volatile(device) };

        // Address it, with endpoint 0 set up for its speed.
        let input = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
        let mut ep0 = Ring::new().ok_or(MEMORY)?;
        let packet = match speed {
            2 | 1 => 8, // low and full speed: 8 to start with
            3 => 64,
            _ => 512,
        };
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        put(4, 0b11); // add the slot and endpoint 0
        self.slot_context(input, &place, 1, None);
        put(2 * c + 4, 3 << 1 | 4 << 3 | packet << 16); // 3 retries, control endpoint
        put(2 * c + 8, ep0.base as u32 | 1);
        put(2 * c + 12, (ep0.base >> 32) as u32);
        put(2 * c + 16, 8);
        self.command(input, 0, ADDRESS_DEVICE << 10 | (slot as u32) << 24).ok_or("it didn't take an address")?;

        let buffer = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
        let data = memory::phys_to_virt(buffer) as *const u8;
        let byte = |i: usize| unsafe { data.add(i).read_volatile() };
        // The device descriptor's first 8 bytes say endpoint 0's real size.
        self.control(slot, &mut ep0, [0x80, 6, 0, 1, 0, 0, 8, 0], buffer).ok_or("it didn't say what it is")?;
        let real_packet = if speed >= 4 { 1 << byte(7).min(10) } else { byte(7) as u32 };
        if real_packet != packet && real_packet >= 8 {
            put(4, 0b10);
            put(2 * c + 4, 3 << 1 | 4 << 3 | real_packet << 16);
            self.command(input, 0, EVALUATE_CONTEXT << 10 | (slot as u32) << 24).ok_or("it didn't take its packet size")?;
        }

        // The configuration descriptor: look for a boot keyboard or mouse.
        self.control(slot, &mut ep0, [0x80, 6, 0, 2, 0, 0, 255, 0], buffer).ok_or("it didn't describe its configuration")?;
        let total = (byte(2) as usize | (byte(3) as usize) << 8).min(255);
        let configuration = byte(5);
        let (mut at, mut found) = (0, None);
        let mut interface = (0u8, None::<Kind>);
        // A mass storage interface (SCSI commands, bulk-only transport) and
        // its bulk endpoints: number and packet size.
        let mut storage_interface = false;
        let (mut bulk_in, mut bulk_out) = (None, None);
        // A hub interface, and its interrupt endpoint: number, packet size
        // and interval.
        let (mut hub_interface, mut hub_endpoint) = (false, None);
        // A phone sharing its connection: the control interface (and
        // whether it speaks RNDIS or CDC Ethernet), the data interface and
        // the alternate setting with its endpoints, those bulk endpoints,
        // and (CDC Ethernet) the string with the address to use.
        let mut net_control: Option<(u8, bool)> = None;
        let mut net_data: Option<(u8, u8)> = None;
        let mut data_interface = false;
        let (mut net_in, mut net_out) = (None, None);
        let mut mac_string = 0u8;
        // A Bluetooth controller's interface: its interrupt endpoint
        // (number, packet size, interval) and bulk ones (number, size).
        let mut radio_interface = false;
        let (mut radio_events, mut radio_in, mut radio_out) = (None, None, None);
        while at + 1 < total {
            let (length, kind) = (byte(at) as usize, byte(at + 1));
            if length == 0 {
                break;
            }
            match kind {
                4 => {
                    let class = (byte(at + 5), byte(at + 6), byte(at + 7));
                    let protocol = match class {
                        (3, 1, 1) => Some(Kind::Keyboard),
                        (3, 1, 2) => Some(Kind::Mouse),
                        _ => None,
                    };
                    interface = (byte(at + 2), protocol);
                    hub_interface = class.0 == 9 && hub_endpoint.is_none();
                    storage_interface = class == (8, 6, 0x50) && (bulk_in.is_none() || bulk_out.is_none());
                    let rndis = matches!(class, (0xE0, 0x01, 0x03) | (0x02, 0x02, 0xFF) | (0xEF, 0x04, 0x01));
                    if net_control.is_none() && (rndis || class == (0x02, 0x06, 0x00)) {
                        net_control = Some((byte(at + 2), rndis));
                    }
                    radio_interface = class == (0xE0, 0x01, 0x01) && byte(at + 3) == 0;
                    data_interface = class.0 == 0x0A && net_control.is_some() && (net_in.is_none() || net_out.is_none());
                    if data_interface {
                        net_data = Some((byte(at + 2), byte(at + 3)));
                    }
                }
                // CDC Ethernet's own description: which string holds the
                // address.
                0x24 if length >= 4 && byte(at + 2) == 0x0F => mac_string = byte(at + 3),
                // (Endpoint 0 is the control channel every device has: one
                // that claims it is broken or crafted, and is passed over.)
                5 if byte(at + 2) & 0xF != 0 => {
                    let (address, attributes) = (byte(at + 2), byte(at + 3));
                    let max_packet = (byte(at + 4) as u32 | (byte(at + 5) as u32) << 8) & 0x7FF;
                    if let (number, Some(kind)) = interface
                        && found.is_none()
                        && address & 0x80 != 0
                        && attributes & 3 == 3
                    {
                        found = Some((kind, number, address & 0xF, max_packet, byte(at + 6)));
                    }
                    if hub_interface && address & 0x80 != 0 && attributes & 3 == 3 {
                        hub_endpoint = hub_endpoint.or(Some((address & 0xF, max_packet, byte(at + 6))));
                    }
                    if storage_interface && attributes & 3 == 2 {
                        let endpoint = Some((address & 0xF, max_packet));
                        if address & 0x80 != 0 {
                            bulk_in = bulk_in.or(endpoint);
                        } else {
                            bulk_out = bulk_out.or(endpoint);
                        }
                    }
                    if data_interface && attributes & 3 == 2 {
                        let endpoint = Some((address & 0xF, max_packet));
                        if address & 0x80 != 0 {
                            net_in = net_in.or(endpoint);
                        } else {
                            net_out = net_out.or(endpoint);
                        }
                    }
                    if radio_interface {
                        match (attributes & 3, address & 0x80 != 0) {
                            (3, true) => radio_events = radio_events.or(Some((address & 0xF, max_packet, byte(at + 6)))),
                            (2, true) => radio_in = radio_in.or(Some((address & 0xF, max_packet))),
                            (2, false) => radio_out = radio_out.or(Some((address & 0xF, max_packet))),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            at += length;
        }
        if let Some(endpoint) = hub_endpoint {
            self.control(slot, &mut ep0, [0x00, 9, configuration, 0, 0, 0, 0, 0], buffer).ok_or("it didn't switch on")?;
            return self.set_up_hub(slot, place, ep0, input, buffer, endpoint);
        }
        if let (Some((control, rndis)), Some((data, alternate)), Some(inward), Some(outward)) = (net_control, net_data, net_in, net_out) {
            self.control(slot, &mut ep0, [0x00, 9, configuration, 0, 0, 0, 0, 0], buffer).ok_or("it didn't switch on")?;
            // CDC Ethernet's data interface carries frames only in its
            // second setting.
            if alternate != 0 {
                self.control(slot, &mut ep0, [0x01, 11, alternate, 0, data, 0, 0, 0], buffer).ok_or("its network side didn't switch on")?;
            }
            return self.attach_net(slot, place, &mut ep0, input, buffer, (control, rndis, mac_string), inward, outward);
        }
        if let (Some(events), Some(inward), Some(outward)) = (radio_events, radio_in, radio_out) {
            self.control(slot, &mut ep0, [0x00, 9, configuration, 0, 0, 0, 0, 0], buffer).ok_or("it didn't switch on")?;
            return self.attach_bluetooth(slot, place, ep0, input, buffer, events, inward, outward);
        }
        let Some((kind, number, endpoint_number, max_packet, interval)) = found else {
            let (Some(inward), Some(outward)) = (bulk_in, bulk_out) else { return Err(UNSUPPORTED) };
            self.control(slot, &mut ep0, [0x00, 9, configuration, 0, 0, 0, 0, 0], buffer).ok_or("it didn't switch on")?;
            return self.attach_drive(slot, place, input, inward, outward);
        };

        // Turn the configuration on, and ask for boot reports.
        self.control(slot, &mut ep0, [0x00, 9, configuration, 0, 0, 0, 0, 0], buffer).ok_or("it didn't switch on")?;
        self.control(slot, &mut ep0, [0x21, 0x0B, 0, 0, number, 0, 0, 0], buffer);
        if kind == Kind::Keyboard {
            self.control(slot, &mut ep0, [0x21, 0x0A, 0, 0, number, 0, 0, 0], buffer);
        }

        // The interrupt endpoint that brings the reports.
        let endpoint = endpoint_number * 2 + 1;
        let ring = Ring::new().ok_or(MEMORY)?;
        unsafe { core::ptr::write_bytes(context as *mut u8, 0, 4096) };
        let e = (endpoint as u64 + 1) * c;
        put(4, 1 | 1 << endpoint);
        self.slot_context(input, &place, endpoint as u32, None);
        put(e, poll_interval(speed, interval) << 16);
        put(e + 4, 3 << 1 | 7 << 3 | max_packet << 16); // interrupt in
        put(e + 8, ring.base as u32 | 1);
        put(e + 12, (ring.base >> 32) as u32);
        put(e + 16, max_packet | max_packet << 16);
        self.command(input, 0, CONFIGURE_ENDPOINT << 10 | (slot as u32) << 24).ok_or("its endpoint couldn't be set up")?;

        let mut device = Device { slot, place, kind, endpoint, ring, keys: Keys::new(), reports: 0 };
        // Each report lands in its own 64 bytes of the page.
        for i in 0..8u64 {
            device.ring.push(buffer + i * 64, max_packet.min(64), NORMAL << 10 | 1 << 5);
        }
        write32(self.doorbells + slot as u64 * 4, endpoint as u32);
        self.devices.push(device);
        Ok(())
    }

    /// Sets up a USB drive's bulk endpoints and asks it what it is and how
    /// big. It becomes a disk once the USB thread sees it in `plugged`.
    fn attach_drive(&mut self, slot: u8, place: Place, input: u64, inward: (u8, u32), outward: (u8, u32)) -> Result<(), &'static str> {
        const MEMORY: &str = "there wasn't the memory for it";
        let (in_endpoint, out_endpoint) = (inward.0 * 2 + 1, outward.0 * 2);
        let (in_ring, out_ring) = (Ring::new().ok_or(MEMORY)?, Ring::new().ok_or(MEMORY)?);
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        unsafe { core::ptr::write_bytes(context as *mut u8, 0, 4096) };
        put(4, 1 | 1 << in_endpoint | 1 << out_endpoint);
        self.slot_context(input, &place, in_endpoint.max(out_endpoint) as u32, None);
        // Bulk in is endpoint type 6, bulk out type 2.
        for (endpoint, kind, packet, ring) in [(in_endpoint, 6, inward.1, &in_ring), (out_endpoint, 2, outward.1, &out_ring)] {
            let e = (endpoint as u64 + 1) * c;
            put(e + 4, 3 << 1 | kind << 3 | packet << 16);
            put(e + 8, ring.base as u32 | 1);
            put(e + 12, (ring.base >> 32) as u32);
            put(e + 16, packet);
        }
        self.command(input, 0, CONFIGURE_ENDPOINT << 10 | (slot as u32) << 24).ok_or("its endpoints couldn't be set up")?;

        let id = NEXT_DRIVE.fetch_add(1, Ordering::Relaxed);
        let wanted = if place.speed >= 4 { SUPER_SPEED_TRANSFER } else { HIGH_SPEED_TRANSFER };
        let pages = (wanted / 4096) as u64;
        let wrappers = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
        // A run of pages; failing that, one (and a page per command).
        let (data, data_pages, max_transfer) = match memory::allocate_contiguous(pages) {
            Some(run) => (run, pages, wanted),
            None => match memory::allocate_zeroed_frame() {
                Some(page) => (page, 1, 4096),
                None => {
                    memory::free_frame(wrappers);
                    return Err(MEMORY);
                }
            },
        };
        self.drives.push(Drive {
            id,
            slot,
            place,
            in_endpoint,
            out_endpoint,
            in_ring,
            out_ring,
            wrappers,
            data,
            data_pages,
            max_transfer,
            in_packet: inward.1.max(1),
            out_packet: outward.1.max(1),
            tag: 0,
        });
        let index = self.drives.len() - 1;
        let page = memory::phys_to_virt(data) as *const u8;
        let bytes = |range: core::ops::Range<usize>| unsafe { core::slice::from_raw_parts(page.add(range.start), range.len()) };

        // INQUIRY: who made it, and what it is.
        let described = self.scsi(index, &[0x12, 0, 0, 0, 36, 0], true, 36).map(|()| {
            let text = |range| String::from(core::str::from_utf8(bytes(range)).unwrap_or("").trim());
            let name = format!("{} {}", text(8..16), text(16..32));
            String::from(name.trim())
        });
        // TEST UNIT READY until it is (asking what's wrong in between, which
        // clears a "just plugged in" notice), then READ CAPACITY(10).
        for _ in 0..20 {
            if self.scsi(index, &[0; 6], false, 0).is_some() {
                break;
            }
            let _ = self.scsi(index, &[0x03, 0, 0, 0, 18, 0], true, 18);
            scheduler::sleep(50);
        }
        let capacity = self.scsi(index, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], true, 8).map(|()| {
            let last = u32::from_be_bytes(bytes(0..4).try_into().unwrap());
            let block = u32::from_be_bytes(bytes(4..8).try_into().unwrap());
            (last as u64 + 1, block)
        });
        let result = match (described, capacity) {
            (None, _) => Err("it didn't say what it is"),
            (_, None) => Err("it didn't say how big it is (is there a card in it?)"),
            (_, Some((_, block))) if block != 512 => Err("its sectors aren't 512 bytes, which isn't supported yet"),
            (Some(name), Some((sectors, _))) => {
                self.plugged.push((id, if name.is_empty() { String::from("USB drive") } else { name }, sectors));
                return Ok(());
            }
        };
        if let Some(drive) = self.drives.pop() {
            drive.free();
        }
        result
    }

    /// Sets up a phone sharing its connection: its bulk endpoints, then
    /// (RNDIS) the conversation that starts it, and the address to use on
    /// the link. It reaches the network once the USB thread sees it in
    /// `net_plugged`.
    #[allow(clippy::too_many_arguments)]
    fn attach_net(
        &mut self,
        slot: u8,
        place: Place,
        ep0: &mut Ring,
        input: u64,
        buffer: u64,
        (control, rndis, mac_string): (u8, bool, u8),
        inward: (u8, u32),
        outward: (u8, u32),
    ) -> Result<(), &'static str> {
        const MEMORY: &str = "there wasn't the memory for it";
        let (in_endpoint, out_endpoint) = (inward.0 * 2 + 1, outward.0 * 2);
        let (in_ring, out_ring) = (Ring::new().ok_or(MEMORY)?, Ring::new().ok_or(MEMORY)?);
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        unsafe { core::ptr::write_bytes(context as *mut u8, 0, 4096) };
        put(4, 1 | 1 << in_endpoint | 1 << out_endpoint);
        self.slot_context(input, &place, in_endpoint.max(out_endpoint) as u32, None);
        for (endpoint, kind, packet, ring) in [(in_endpoint, 6, inward.1, &in_ring), (out_endpoint, 2, outward.1, &out_ring)] {
            let e = (endpoint as u64 + 1) * c;
            put(e + 4, 3 << 1 | kind << 3 | packet << 16);
            put(e + 8, ring.base as u32 | 1);
            put(e + 12, (ring.base >> 32) as u32);
            put(e + 16, 1514);
        }
        self.command(input, 0, CONFIGURE_ENDPOINT << 10 | (slot as u32) << 24).ok_or("its endpoints couldn't be set up")?;

        let mac = if rndis { self.rndis_start(slot, ep0, buffer, control)? } else { self.ecm_address(slot, ep0, buffer, control, mac_string)? };
        let send_page = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
        let name = String::from(if rndis { "Phone sharing its connection (USB, RNDIS)" } else { "USB network (CDC Ethernet)" });
        let link = Arc::new(Link::new(mac, name, false));
        let mut device = NetDevice {
            slot,
            place,
            rndis,
            in_endpoint,
            out_endpoint,
            in_ring,
            out_ring,
            out_packet: outward.1.max(8),
            send_page,
            link: link.clone(),
            frames_in: 0,
            frames_out: 0,
        };
        // Pages for frames to arrive in, each a transfer that ends at the
        // end of what came (a short packet).
        for _ in 0..NET_RECEIVE_PAGES {
            let page = memory::allocate_zeroed_frame().ok_or(MEMORY)?;
            device.in_ring.push(page, 4096, NORMAL << 10 | 1 << 5 | 1 << 2);
        }
        write32(self.doorbells + slot as u64 * 4, in_endpoint as u32);
        self.nets.push(device);
        self.net_plugged.push(link);
        Ok(())
    }

    /// Sets up a Bluetooth controller's endpoints: its interrupt one (for
    /// events) and its bulk ones, each with transfers waiting.
    #[allow(clippy::too_many_arguments)]
    fn attach_bluetooth(&mut self, slot: u8, place: Place, mut ep0: Ring, input: u64, buffer: u64, events: (u8, u32, u8), inward: (u8, u32), outward: (u8, u32)) -> Result<(), &'static str> {
        const MEMORY: &str = "there wasn't the memory for it";
        // Its IDs, from the whole device descriptor.
        self.control(slot, &mut ep0, [0x80, 6, 0, 1, 0, 0, 18, 0], buffer).ok_or("it didn't say what it is")?;
        let data = memory::phys_to_virt(buffer) as *const u8;
        let word = |at: usize| unsafe { data.add(at).read_volatile() as u16 | (data.add(at + 1).read_volatile() as u16) << 8 };
        let (vendor, product) = (word(8), word(10));
        let (event_endpoint, in_endpoint, out_endpoint) = (events.0 * 2 + 1, inward.0 * 2 + 1, outward.0 * 2);
        let (event_ring, in_ring, out_ring) = (Ring::new().ok_or(MEMORY)?, Ring::new().ok_or(MEMORY)?, Ring::new().ok_or(MEMORY)?);
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        unsafe { core::ptr::write_bytes(context as *mut u8, 0, 4096) };
        put(4, 1 | 1 << event_endpoint | 1 << in_endpoint | 1 << out_endpoint);
        self.slot_context(input, &place, event_endpoint.max(in_endpoint).max(out_endpoint) as u32, None);
        let e = (event_endpoint as u64 + 1) * c;
        put(e, poll_interval(place.speed, events.2) << 16);
        put(e + 4, 3 << 1 | 7 << 3 | events.1 << 16); // interrupt in
        put(e + 8, event_ring.base as u32 | 1);
        put(e + 12, (event_ring.base >> 32) as u32);
        put(e + 16, events.1 | events.1 << 16);
        for (endpoint, kind, packet, ring) in [(in_endpoint, 6, inward.1, &in_ring), (out_endpoint, 2, outward.1, &out_ring)] {
            let e = (endpoint as u64 + 1) * c;
            put(e + 4, 3 << 1 | kind << 3 | packet << 16);
            put(e + 8, ring.base as u32 | 1);
            put(e + 12, (ring.base >> 32) as u32);
            put(e + 16, 1024);
        }
        self.command(input, 0, CONFIGURE_ENDPOINT << 10 | (slot as u32) << 24).ok_or("its endpoints couldn't be set up")?;
        let (event_page, in_page, out_page) = (
            memory::allocate_zeroed_frame().ok_or(MEMORY)?,
            memory::allocate_zeroed_frame().ok_or(MEMORY)?,
            memory::allocate_zeroed_frame().ok_or(MEMORY)?,
        );
        let mut radio = Bluetooth { slot, place, vendor, product, ep0: Some(ep0), page: buffer, event_endpoint, event_ring, in_endpoint, in_ring, out_endpoint, out_ring, out_page };
        for i in 0..BLUETOOTH_EVENT_PIECES {
            radio.event_ring.push(event_page + i * 64, 64, NORMAL << 10 | COMPLETION_EVENT | SHORT_EVENT);
        }
        for i in 0..BLUETOOTH_BULK_PIECES {
            radio.in_ring.push(in_page + i * 1024, 1024, NORMAL << 10 | COMPLETION_EVENT | SHORT_EVENT);
        }
        write32(self.doorbells + slot as u64 * 4, event_endpoint as u32);
        write32(self.doorbells + slot as u64 * 4, in_endpoint as u32);
        self.bluetooth.push(radio);
        BLUETOOTH_VENDOR.store(vendor as u32, Ordering::Relaxed);
        Ok(())
    }

    /// What came from a Bluetooth controller's interrupt or bulk in
    /// endpoint: handed to `bluetooth`, and the buffer put back.
    fn bluetooth_received(&mut self, index: usize, event: [u32; 4], bulk: bool) {
        let doorbells = self.doorbells;
        let radio = &mut self.bluetooth[index];
        let trb = event[0] as u64 | (event[1] as u64) << 32;
        let buffer = unsafe { (memory::phys_to_virt(trb) as *const u64).read_volatile() };
        let size = if bulk { 1024 } else { 64 };
        if matches!(event[2] >> 24, SUCCESS | SHORT_PACKET) {
            let length = (size as usize).saturating_sub((event[2] & 0xFF_FFFF) as usize);
            let data = unsafe { core::slice::from_raw_parts(memory::phys_to_virt(buffer) as *const u8, length) };
            crate::bluetooth::received(bulk, data);
        }
        let (ring, endpoint) = if bulk { (&mut radio.in_ring, radio.in_endpoint) } else { (&mut radio.event_ring, radio.event_endpoint) };
        ring.push(buffer, size, NORMAL << 10 | COMPLETION_EVENT | SHORT_EVENT);
        write32(doorbells + radio.slot as u64 * 4, endpoint as u32);
    }

    /// An HCI command packet to the Bluetooth controller (a class request
    /// on endpoint 0).
    fn bluetooth_command(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        let radio = self.bluetooth.first_mut().ok_or("there's no Bluetooth controller")?;
        if packet.len() > 2048 {
            return Err("a command too big to send");
        }
        let (slot, page) = (radio.slot, radio.page);
        let mut ep0 = radio.ep0.take().ok_or("a command is already being sent")?;
        unsafe { core::ptr::copy_nonoverlapping(packet.as_ptr(), memory::phys_to_virt(page) as *mut u8, packet.len()) };
        let length = (packet.len() as u16).to_le_bytes();
        let sent = self.control(slot, &mut ep0, [0x20, 0, 0, 0, 0, 0, length[0], length[1]], page);
        if let Some(radio) = self.bluetooth.iter_mut().find(|r| r.slot == slot) {
            radio.ep0 = Some(ep0);
        }
        sent.ok_or("the controller didn't take the command")
    }

    /// Bytes to the Bluetooth controller's bulk out endpoint (Intel's
    /// firmware, in its bootloader), waiting until they've gone.
    fn bluetooth_bulk(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        let doorbells = self.doorbells;
        let radio = self.bluetooth.first_mut().ok_or("there's no Bluetooth controller")?;
        if bytes.is_empty() || bytes.len() > 4096 {
            return Err("data the wrong size to send");
        }
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), memory::phys_to_virt(radio.out_page) as *mut u8, bytes.len()) };
        let last = radio.out_ring.push(radio.out_page, bytes.len() as u32, NORMAL << 10 | COMPLETION_EVENT);
        let (slot, endpoint) = (radio.slot, radio.out_endpoint);
        write32(doorbells + slot as u64 * 4, endpoint as u32);
        let event = self.wait_event(|e| (e[3] >> 10) & 0x3F == TRANSFER_EVENT && (e[3] >> 24) as u8 == slot && (e[0] as u64 | (e[1] as u64) << 32) == last);
        match event {
            Some(event) if event[2] >> 24 == SUCCESS => Ok(()),
            Some(_) => Err("the controller didn't take the data"),
            None => Err("the data didn't go within a second"),
        }
    }

    /// RNDIS: starts the device (transfers to us at most a page each),
    /// asks it the address to use on the link, and asks it to pass on
    /// frames for us, broadcasts and multicasts.
    fn rndis_start(&mut self, slot: u8, ep0: &mut Ring, buffer: u64, control: u8) -> Result<[u8; 6], &'static str> {
        self.rndis_request(slot, ep0, buffer, control, RNDIS_INITIALIZE, &[1, 0, 4096])?;
        // (The question carries room for the answer, as devices expect.)
        let reply = self.rndis_request(slot, ep0, buffer, control, RNDIS_QUERY, &[OID_PERMANENT_ADDRESS, 8, 20, 0, 0, 0])?;
        let word = |at: usize| reply.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
        // The answer's length and where it is (counted from the request id).
        let (length, offset) = (word(16), word(20));
        let at = 8 + offset;
        let mac: [u8; 6] = reply.get(at..at + 6).filter(|_| length >= 6).ok_or("it didn't give an address for the link")?.try_into().unwrap();
        self.rndis_request(slot, ep0, buffer, control, RNDIS_SET, &[OID_PACKET_FILTER, 4, 20, 0, PACKET_FILTER])?;
        Ok(mac)
    }

    /// Sends one RNDIS control message (its type, its length, a request id,
    /// then `fields`) and returns the reply, once it says it went well. The
    /// reply is asked for until there is one.
    fn rndis_request(&mut self, slot: u8, ep0: &mut Ring, buffer: u64, control: u8, kind: u32, fields: &[u32]) -> Result<Vec<u8>, &'static str> {
        let page = memory::phys_to_virt(buffer) as *mut u8;
        let length = 12 + 4 * fields.len() as u32;
        let mut message = Vec::with_capacity(length as usize);
        for word in [kind, length, kind].iter().chain(fields) {
            message.extend_from_slice(&word.to_le_bytes());
        }
        unsafe { core::ptr::copy_nonoverlapping(message.as_ptr(), page, message.len()) };
        let (refused, turned_down) = match kind {
            RNDIS_INITIALIZE => ("it didn't take the network's start-up message", "it turned down the network's start-up message"),
            RNDIS_QUERY => ("it didn't take the question for its address", "it wouldn't give its address"),
            _ => ("it didn't take the setting for which frames to pass on", "it turned down the setting for which frames to pass on"),
        };
        let send = [0x21, 0x00, 0, 0, control, 0, length as u8, (length >> 8) as u8];
        self.control(slot, ep0, send, buffer).ok_or(refused)?;
        for _ in 0..50 {
            unsafe { core::ptr::write_bytes(page, 0, 16) };
            if self.control(slot, ep0, [0xA1, 0x01, 0, 0, control, 0, 0x00, 0x10], buffer).is_some() {
                let reply = unsafe { core::slice::from_raw_parts(page as *const u8, 4096) };
                let word = |at: usize| u32::from_le_bytes(reply[at..at + 4].try_into().unwrap());
                if word(0) == kind | RNDIS_COMPLETE {
                    if word(12) != 0 {
                        return Err(turned_down);
                    }
                    return Ok(reply[..(word(4) as usize).clamp(16, 4096)].to_vec());
                }
            }
            scheduler::sleep(10);
        }
        Err("it never answered over its network control channel")
    }

    /// CDC Ethernet: the address to use on the link, from the string the
    /// device names (twelve hex digits); and asks it to pass on frames for
    /// us, broadcasts and multicasts.
    fn ecm_address(&mut self, slot: u8, ep0: &mut Ring, buffer: u64, control: u8, string: u8) -> Result<[u8; 6], &'static str> {
        const NO_ADDRESS: &str = "it didn't give an address for the link";
        if string == 0 {
            return Err(NO_ADDRESS);
        }
        self.control(slot, ep0, [0x80, 6, string, 3, 0x09, 0x04, 64, 0], buffer).ok_or(NO_ADDRESS)?;
        let bytes = unsafe { core::slice::from_raw_parts(memory::phys_to_virt(buffer) as *const u8, 64) };
        let text: Vec<u8> = bytes[2..(bytes[0] as usize).clamp(2, 64)].chunks(2).map(|pair| pair[0]).collect();
        let mut mac = [0u8; 6];
        for (i, byte) in mac.iter_mut().enumerate() {
            let pair = text.get(2 * i..2 * i + 2).and_then(|p| core::str::from_utf8(p).ok()).ok_or(NO_ADDRESS)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| NO_ADDRESS)?;
        }
        let _ = self.control(slot, ep0, [0x21, 0x43, 0x1C, 0, control, 0, 0, 0], buffer);
        Ok(mac)
    }

    /// Frames from a phone: handed to the network, then the page goes back
    /// for more.
    fn net_received(&mut self, index: usize, event: [u32; 4]) {
        let doorbells = self.doorbells;
        let device = &mut self.nets[index];
        let trb = event[0] as u64 | (event[1] as u64) << 32;
        let page = unsafe { (memory::phys_to_virt(trb) as *const u64).read_volatile() };
        if !matches!(event[2] >> 24, SUCCESS | SHORT_PACKET) {
            // The endpoint stopped: the phone went, or broke off.
            device.link.alive.store(false, Ordering::Relaxed);
            return;
        }
        let length = 4096usize.saturating_sub((event[2] & 0xFF_FFFF) as usize);
        let data = unsafe { core::slice::from_raw_parts(memory::phys_to_virt(page) as *const u8, length) };
        let mut frames = Vec::new();
        if device.rndis {
            // One or more data messages, each a header and a frame.
            let mut at = 0;
            while at + RNDIS_HEADER <= length {
                let word = |offset: usize| u32::from_le_bytes(data[at + offset..at + offset + 4].try_into().unwrap()) as usize;
                let (kind, size) = (word(0), word(4));
                if size < RNDIS_HEADER || at + size > length {
                    break;
                }
                if kind == RNDIS_PACKET as usize
                    && let Some(frame) = data.get(at + 8 + word(8)..).and_then(|rest| rest.get(..word(12)))
                {
                    frames.push(frame);
                }
                at += size;
            }
        } else {
            frames.push(data);
        }
        {
            let mut queue = device.link.received.lock();
            for frame in frames.into_iter().filter(|f| (14..=1518).contains(&f.len())) {
                if queue.len() < 256 {
                    queue.push_back(frame.to_vec());
                    device.frames_in += 1;
                }
            }
        }
        device.in_ring.push(page, 4096, NORMAL << 10 | 1 << 5 | 1 << 2);
        write32(doorbells + device.slot as u64 * 4, device.in_endpoint as u32);
    }

    /// Sends a frame to a phone, and waits for it to go (its page is used
    /// again for the next).
    fn net_send(&mut self, index: usize, frame: &[u8]) {
        let doorbells = self.doorbells;
        let device = &mut self.nets[index];
        if !device.link.alive.load(Ordering::Relaxed) || frame.len() > 1518 {
            return;
        }
        let page = memory::phys_to_virt(device.send_page) as *mut u8;
        let mut length = frame.len();
        unsafe {
            if device.rndis {
                length += RNDIS_HEADER;
                // A transfer of whole packets would look unfinished, so the
                // message takes a byte of padding after the frame instead.
                let pad = (length as u32 % device.out_packet == 0) as usize;
                let mut header = [0u8; RNDIS_HEADER];
                header[0..4].copy_from_slice(&RNDIS_PACKET.to_le_bytes());
                header[4..8].copy_from_slice(&((length + pad) as u32).to_le_bytes());
                header[8..12].copy_from_slice(&(RNDIS_HEADER as u32 - 8).to_le_bytes());
                header[12..16].copy_from_slice(&(frame.len() as u32).to_le_bytes());
                core::ptr::copy_nonoverlapping(header.as_ptr(), page, RNDIS_HEADER);
                core::ptr::copy_nonoverlapping(frame.as_ptr(), page.add(RNDIS_HEADER), frame.len());
                if pad == 1 {
                    *page.add(length) = 0;
                    length += 1;
                }
            } else {
                core::ptr::copy_nonoverlapping(frame.as_ptr(), page, frame.len());
            }
        }
        // CDC Ethernet ends a transfer of whole packets with an empty one.
        let last = if !device.rndis && length as u32 % device.out_packet == 0 {
            device.out_ring.push(device.send_page, length as u32, NORMAL << 10);
            device.out_ring.push(0, 0, NORMAL << 10 | 1 << 5)
        } else {
            device.out_ring.push(device.send_page, length as u32, NORMAL << 10 | 1 << 5)
        };
        let (slot, endpoint) = (device.slot, device.out_endpoint);
        device.frames_out += 1;
        write32(doorbells + slot as u64 * 4, endpoint as u32);
        let sent = self.wait_event(|e| (e[3] >> 10) & 0x3F == TRANSFER_EVENT && (e[3] >> 24) as u8 == slot && (e[0] as u64 | (e[1] as u64) << 32) == last);
        if sent.is_none() {
            self.nets[index].link.alive.store(false, Ordering::Relaxed);
        }
    }

    /// Sets up a hub: its interrupt endpoint, which says when ports change;
    /// then power for every port, and whatever is plugged into them.
    fn set_up_hub(&mut self, slot: u8, place: Place, mut ep0: Ring, input: u64, buffer: u64, (number, max_packet, interval): (u8, u32, u8)) -> Result<(), &'static str> {
        if place.depth() >= 5 {
            return Err("it's behind too many other hubs (five is the most)");
        }
        let superspeed = place.speed >= 4;
        let data = memory::phys_to_virt(buffer) as *const u8;
        let byte = |i: usize| unsafe { data.add(i).read_volatile() };
        // The hub descriptor: how many ports, and how long their power takes
        // to come on (in 2 ms units).
        let kind = if superspeed { 0x2A } else { 0x29 };
        self.control(slot, &mut ep0, [0xA0, 6, 0, kind, 0, 0, 16, 0], buffer).ok_or("it didn't describe itself as a hub")?;
        let ports = byte(2).min(15);
        let characteristics = byte(3) as u32 | (byte(4) as u32) << 8;
        let power_on = byte(5) as u64 * 2;
        if superspeed {
            // SuperSpeed hubs route by their depth, so they need telling it.
            self.control(slot, &mut ep0, [0x20, 12, place.depth() as u8, 0, 0, 0, 0, 0], buffer).ok_or("it didn't take its depth")?;
        }
        // How long a high speed hub's translator needs between transactions.
        let think = if place.speed == 3 { (characteristics >> 5) & 3 } else { 0 };

        let endpoint = number * 2 + 1;
        let ring = Ring::new().ok_or("there wasn't the memory for it")?;
        let c = self.context;
        let context = memory::phys_to_virt(input);
        let put = |offset: u64, value: u32| unsafe { ((context + offset) as *mut u32).write_volatile(value) };
        unsafe { core::ptr::write_bytes(context as *mut u8, 0, 4096) };
        let e = (endpoint as u64 + 1) * c;
        put(4, 1 | 1 << endpoint);
        self.slot_context(input, &place, endpoint as u32, Some((ports, think)));
        put(e, poll_interval(place.speed, interval) << 16);
        put(e + 4, 3 << 1 | 7 << 3 | max_packet << 16); // interrupt in
        put(e + 8, ring.base as u32 | 1);
        put(e + 12, (ring.base >> 32) as u32);
        put(e + 16, max_packet | max_packet << 16);
        self.command(input, 0, CONFIGURE_ENDPOINT << 10 | (slot as u32) << 24).ok_or("its endpoint couldn't be set up")?;
        // Some controllers take a hub's details only this way.
        put(4, 1);
        self.command(input, 0, EVALUATE_CONTEXT << 10 | (slot as u32) << 24);

        let mut hub = Hub { slot, place, ports, superspeed, ep0: Some(ep0), endpoint, ring, buffer };
        hub.ring.push(buffer + CHANGED, max_packet.clamp(1, 64), NORMAL << 10 | 1 << 5);
        write32(self.doorbells + slot as u64 * 4, endpoint as u32);
        self.hubs.push(hub);

        // Power for every port, then a look at each.
        for port in 1..=ports {
            self.hub_request(slot, [0x23, 3, PORT_POWER, 0, port, 0, 0, 0]);
        }
        scheduler::sleep(power_on.max(20) + 100);
        for port in 1..=ports {
            self.hub_port_changed(slot, port);
        }
        Ok(())
    }

    /// A request to the hub in `slot`, on its endpoint 0, with any data at
    /// the start of its buffer.
    fn hub_request(&mut self, slot: u8, setup: [u8; 8]) -> Option<()> {
        let hub = self.hubs.iter_mut().find(|h| h.slot == slot)?;
        let (buffer, mut ring) = (hub.buffer, hub.ep0.take()?);
        let result = self.control(slot, &mut ring, setup, buffer);
        if let Some(hub) = self.hubs.iter_mut().find(|h| h.slot == slot) {
            hub.ep0 = Some(ring);
        }
        result
    }

    /// A hub port's status and what changed since the changes were last
    /// acknowledged.
    fn hub_port_status(&mut self, slot: u8, port: u8) -> Option<(u16, u16)> {
        self.hub_request(slot, [0xA3, 0, 0, 0, port, 0, 4, 0])?;
        let buffer = self.hubs.iter().find(|h| h.slot == slot)?.buffer;
        let data = memory::phys_to_virt(buffer) as *const u16;
        Some(unsafe { (data.read_volatile(), data.add(1).read_volatile()) })
    }

    /// Acknowledges a hub port's changes, each with its own "clear" feature.
    fn clear_port_changes(&mut self, slot: u8, port: u8, change: u16, superspeed: bool) {
        const USB2: [(u16, u8); 5] = [(1 << 0, 16), (1 << 1, 17), (1 << 2, 18), (1 << 3, 19), (1 << 4, 20)];
        const USB3: [(u16, u8); 6] = [(1 << 0, 16), (1 << 3, 19), (1 << 4, 20), (1 << 5, 29), (1 << 6, 25), (1 << 7, 26)];
        let features: &[(u16, u8)] = if superspeed { &USB3 } else { &USB2 };
        for &(bit, feature) in features {
            if change & bit != 0 {
                self.hub_request(slot, [0x23, 1, feature, 0, port, 0, 0, 0]);
            }
        }
    }

    /// Looks at a hub port that may have changed: acknowledges the change,
    /// and sets up or lets go of the device there.
    fn hub_port_changed(&mut self, slot: u8, port: u8) {
        let Some(hub) = self.hubs.iter().find(|h| h.slot == slot) else { return };
        let (child, superspeed) = (hub.place.child(port), hub.superspeed);
        let Some((status, change)) = self.hub_port_status(slot, port) else { return };
        self.clear_port_changes(slot, port, change, superspeed);
        let mut known = self.known(&child);
        // Unplugged and plugged back in since we last looked.
        if known && change & 1 != 0 {
            self.detach_place(child);
            known = false;
        }
        if status & 1 != 0 && !known {
            self.attach_behind(slot, port);
        } else if status & 1 == 0 && known {
            self.detach_place(child);
        }
    }

    /// Resets the device on a hub's port, and sets it up.
    fn attach_behind(&mut self, slot: u8, port: u8) {
        let Some(hub) = self.hubs.iter().find(|h| h.slot == slot) else { return };
        let (parent, superspeed) = (hub.place, hub.superspeed);
        let mut place = parent.child(port);
        self.hub_request(slot, [0x23, 3, PORT_RESET, 0, port, 0, 0, 0]);
        // Wait for the hub to say the reset is done (a "warm" one, for
        // SuperSpeed, counts too).
        let mut after = None;
        for _ in 0..50 {
            scheduler::sleep(10);
            match self.hub_port_status(slot, port) {
                Some((status, change)) if change & (1 << 4 | 1 << 5) != 0 => {
                    self.clear_port_changes(slot, port, change, superspeed);
                    after = Some(status);
                    break;
                }
                Some((status, _)) if status & 1 != 0 => {}
                _ => return, // unplugged again, or the hub went away
            }
        }
        let result = match after {
            Some(status) if status & 2 != 0 => {
                scheduler::sleep(10); // a moment to recover from the reset
                place.speed = match () {
                    _ if superspeed => 4,
                    _ if status & (1 << 9) != 0 => 2,
                    _ if status & (1 << 10) != 0 => 3,
                    _ => 1,
                };
                // Low and full speed devices behind a high speed hub are
                // reached through its translator (perhaps a hub or two up).
                place.tt = match place.speed {
                    1 | 2 if parent.speed == 3 => Some((slot, port)),
                    1 | 2 => parent.tt,
                    _ => None,
                };
                self.address(place)
            }
            _ => Err("its hub port didn't switch on"),
        };
        self.settle(place, result);
    }

    /// A hub's bitmap of the ports that changed: look at each, and wait
    /// for the next one.
    fn hub_event(&mut self, index: usize, event: [u32; 4]) {
        if !matches!(event[2] >> 24, SUCCESS | SHORT_PACKET) {
            return; // most likely the hub was unplugged
        }
        let hub = &mut self.hubs[index];
        let (slot, endpoint, ports, buffer) = (hub.slot, hub.endpoint, hub.ports, hub.buffer);
        let bitmap = memory::phys_to_virt(buffer + CHANGED) as *mut u16;
        let changed = unsafe { bitmap.read_volatile() };
        unsafe { bitmap.write_volatile(0) };
        let trb = event[0] as u64 | (event[1] as u64) << 32;
        let size = unsafe { (memory::phys_to_virt(trb + 8) as *const u32).read_volatile() } & 0x1FFFF;
        hub.ring.push(buffer + CHANGED, size.max(1), NORMAL << 10 | 1 << 5);
        write32(self.doorbells + slot as u64 * 4, endpoint as u32);
        // Bit 0 is the hub itself (its power or an overcurrent): acknowledge it.
        if changed & 1 != 0 && self.hub_request(slot, [0xA0, 0, 0, 0, 0, 0, 4, 0]).is_some() {
            let change = unsafe { (memory::phys_to_virt(buffer + 2) as *const u16).read_volatile() };
            for feature in 0..2u8 {
                if change & (1 << feature) != 0 {
                    self.hub_request(slot, [0x20, 1, feature, 0, 0, 0, 0, 0]);
                }
            }
        }
        for port in 1..=ports {
            if changed & (1 << port) != 0 {
                self.hub_port_changed(slot, port);
            }
        }
    }

    /// One bulk transfer for drive `index`: `length` bytes at `buffer`, in
    /// or out, within so many seconds. Returns how many bytes moved.
    ///
    /// A TRB's buffer may not cross a 64 KiB boundary, so a long transfer
    /// is a chain of TRBs, each up to the next boundary, each saying how
    /// many packets are left after it (TD Size). The last asks for an
    /// event when it's done; every one for an event if a short packet
    /// ends the transfer there.
    fn bulk(&mut self, index: usize, inward: bool, buffer: u64, length: u32, seconds: u64) -> Option<u32> {
        const MOST: usize = 8;
        let drive = &mut self.drives[index];
        let (slot, endpoint) = (drive.slot, if inward { drive.in_endpoint } else { drive.out_endpoint });
        let packet = if inward { drive.in_packet } else { drive.out_packet };
        let ring = if inward { &mut drive.in_ring } else { &mut drive.out_ring };
        // Each TRB's address, and where its piece starts in the transfer.
        let mut pieces = [(0u64, 0u32); MOST];
        let mut count = 0;
        let mut done = 0;
        while done < length || count == 0 {
            let start = buffer + done as u64;
            let size = ((0x1_0000 - (start & 0xFFFF)) as u32).min(length - done);
            let last = done + size == length || count == MOST - 1;
            let size = if last { length - done } else { size };
            let packets_left = (length - done - size).div_ceil(packet).min(31);
            let control = NORMAL << 10 | SHORT_EVENT | if last { COMPLETION_EVENT } else { CHAIN };
            pieces[count] = (ring.push(start, size | packets_left << 17, control), done);
            count += 1;
            done += size;
            if last {
                break;
            }
        }
        let pieces = &pieces[..count];
        write32(self.doorbells + slot as u64 * 4, endpoint as u32);
        let event = self.wait_event_for(seconds, |e| {
            (e[3] >> 10) & 0x3F == TRANSFER_EVENT && (e[3] >> 24) as u8 == slot && pieces.iter().any(|p| p.0 == (e[0] as u64 | (e[1] as u64) << 32))
        })?;
        let address = event[0] as u64 | (event[1] as u64) << 32;
        let at = pieces.iter().position(|p| p.0 == address)?;
        // How far the transfer got: to the end of the TRB the event is for,
        // less what that TRB didn't move.
        let end = pieces.get(at + 1).map_or(length, |next| next.1);
        let moved = end - (event[2] & 0xFF_FFFF).min(end - pieces[at].1);
        let complete = at == count - 1 && event[2] >> 24 == SUCCESS;
        (complete || event[2] >> 24 == SHORT_PACKET).then_some(moved)
    }

    /// A SCSI command for drive `index`, wrapped for bulk-only transport,
    /// with `length` bytes of data in (or out of) the drive's data page.
    fn scsi(&mut self, index: usize, command: &[u8], inward: bool, length: u32) -> Option<()> {
        // (Reading, writing, or writing out its cache may take a drive many
        // seconds, now and then: Linux waits as long.)
        let sectors = matches!(command.first(), Some(0x28 | 0x2A));
        let seconds = if sectors || command.first() == Some(&0x35) { 30 } else { 1 };
        let drive = &mut self.drives[index];
        drive.tag = drive.tag.wrapping_add(1);
        let (tag, wrappers, data) = (drive.tag, drive.wrappers, drive.data);
        let mut wrapper = [0u8; 31];
        wrapper[0..4].copy_from_slice(b"USBC");
        wrapper[4..8].copy_from_slice(&tag.to_le_bytes());
        wrapper[8..12].copy_from_slice(&length.to_le_bytes());
        wrapper[12] = if inward { 0x80 } else { 0 };
        wrapper[14] = command.len() as u8;
        wrapper[15..15 + command.len()].copy_from_slice(command);
        unsafe { core::ptr::copy_nonoverlapping(wrapper.as_ptr(), memory::phys_to_virt(wrappers) as *mut u8, 31) };
        self.bulk(index, false, wrappers, 31, seconds)?;
        if length > 0 {
            self.bulk(index, inward, data, length, seconds)?;
        }
        // The status: "USBS", the same tag, and 0 for done. Reading and
        // writing sectors must also have moved everything (nothing left
        // over), or old data would pass for what was asked.
        self.bulk(index, true, wrappers + 64, 13, seconds)?;
        let status = unsafe { core::slice::from_raw_parts(memory::phys_to_virt(wrappers + 64) as *const u8, 13) };
        let complete = !sectors || status[8..12] == [0; 4];
        (status[0..4] == *b"USBS" && status[4..8] == tag.to_le_bytes() && status[12] == 0 && complete).then_some(())
    }

    /// Lets go of whatever is at `place`, and if it's a hub, of everything
    /// behind it.
    fn detach_place(&mut self, place: Place) {
        let gone = |other: &Place| other.same(&place) || other.behind(&place);
        self.unused.retain(|u| !gone(&u.0));
        let mut slots: Vec<u8> = take_where(&mut self.devices, |d| gone(&d.place)).iter().map(|d| d.slot).collect();
        let drives = take_where(&mut self.drives, |d| gone(&d.place));
        for drive in &drives {
            self.unplugged.push(drive.id);
            slots.push(drive.slot);
        }
        slots.extend(take_where(&mut self.hubs, |h| gone(&h.place)).iter().map(|h| h.slot));
        for phone in take_where(&mut self.nets, |n| gone(&n.place)) {
            phone.link.alive.store(false, Ordering::Relaxed);
            slots.push(phone.slot);
        }
        for radio in take_where(&mut self.bluetooth, |b| gone(&b.place)) {
            crate::bluetooth::unplugged();
            slots.push(radio.slot);
            BLUETOOTH_VENDOR.store(self.bluetooth.first().map_or(0, |other| other.vendor as u32), Ordering::Relaxed);
        }
        for slot in slots {
            self.command(0, 0, DISABLE_SLOT << 10 | (slot as u32) << 24);
        }
        // The controller is done with their rings and buffers now.
        for drive in drives {
            drive.free();
        }
    }

    /// How long it can be left alone, in milliseconds, if it doesn't
    /// interrupt before.
    fn patience(&self) -> u64 {
        let holding = self.devices.iter().any(|device| device.keys.holding());
        let sending = self.nets.iter().any(|net| !net.link.to_send.lock().is_empty());
        match self.interrupts {
            // (A key that's held repeats.)
            true if holding || sending || !self.deferred.is_empty() => 4,
            true => 1000,
            false => 4,
        }
    }

    /// Handles whatever happened since last time.
    fn poll(&mut self) {
        let mut events = core::mem::take(&mut self.deferred);
        while let Some(event) = self.next_event() {
            events.push(event);
        }
        // (With all of them taken: told before, it would interrupt again for
        // those still there.)
        if self.interrupts {
            self.heard();
        }
        for event in events {
            match (event[3] >> 10) & 0x3F {
                TRANSFER_EVENT => {
                    let (slot, endpoint) = ((event[3] >> 24) as u8, ((event[3] >> 16) & 0x1F) as u8);
                    if let Some(index) = self.nets.iter().position(|n| n.slot == slot && n.in_endpoint == endpoint) {
                        self.net_received(index, event);
                        continue;
                    }
                    if let Some(index) = self.bluetooth.iter().position(|b| b.slot == slot && (b.event_endpoint == endpoint || b.in_endpoint == endpoint)) {
                        let bulk = self.bluetooth[index].in_endpoint == endpoint;
                        self.bluetooth_received(index, event, bulk);
                        continue;
                    }
                    match self.hubs.iter().position(|h| h.slot == slot && h.endpoint == endpoint) {
                        Some(index) => self.hub_event(index, event),
                        None => self.report(event),
                    }
                }
                PORT_STATUS_CHANGE => {
                    let port = (event[0] >> 24) as u8;
                    let register = self.port(port);
                    let status = read32(register);
                    write32(register, (status & PORT_KEEP) | (status & PORT_CHANGES));
                    if status & CONNECTED != 0 {
                        self.attach(port);
                    } else {
                        self.detach_place(Place::root(port, 0));
                    }
                }
                _ => {}
            }
        }
        // Frames the network has for phones.
        for index in 0..self.nets.len() {
            for _ in 0..NET_SEND_PER_ROUND {
                let Some(frame) = self.nets[index].link.to_send.lock().pop_front() else { break };
                self.net_send(index, &frame);
            }
        }
        // Repeat a held key, as PS/2 keyboards do by themselves.
        self.devices.iter_mut().for_each(|device| device.keys.repeat());
    }

    /// A report from a keyboard or mouse; then the buffer goes back in.
    fn report(&mut self, event: [u32; 4]) {
        let (slot, endpoint) = ((event[3] >> 24) as u8, ((event[3] >> 16) & 0x1F) as u8);
        let Some(index) = self.devices.iter().position(|d| d.slot == slot && d.endpoint == endpoint) else { return };
        let trb = event[0] as u64 | (event[1] as u64) << 32;
        let code = event[2] >> 24;
        let device = &mut self.devices[index];
        let parameter = unsafe { (memory::phys_to_virt(trb) as *const u64).read_volatile() };
        if matches!(code, SUCCESS | SHORT_PACKET) {
            device.reports += 1;
            let data = memory::phys_to_virt(parameter) as *const u8;
            let mut report = [0u8; 8];
            for (i, byte) in report.iter_mut().enumerate() {
                *byte = unsafe { data.add(i).read_volatile() };
            }
            match device.kind {
                Kind::Keyboard => device.keys.report(report),
                Kind::Mouse => {
                    let (dx, dy) = (report[1] as i8 as i32, report[2] as i8 as i32);
                    mouse::inject(dx, dy, -(report[3] as i8 as i32) * mouse::NOTCH_ROWS, report[0] & 0b111);
                }
            }
        }
        let size = unsafe { (memory::phys_to_virt(trb + 8) as *const u32).read_volatile() } & 0x1FFFF;
        device.ring.push(parameter, size.max(8), NORMAL << 10 | 1 << 5);
        write32(self.doorbells + slot as u64 * 4, endpoint as u32);
    }
}

/// Sends an HCI command packet to the Bluetooth controller.
pub fn bluetooth_command(packet: &[u8]) -> Result<(), &'static str> {
    let mut controllers = CONTROLLERS.lock();
    let controller = controllers.iter_mut().find(|c| !c.bluetooth.is_empty()).ok_or("there's no Bluetooth controller")?;
    controller.bluetooth_command(packet)
}

/// Sends bytes on the Bluetooth controller's bulk out endpoint.
pub fn bluetooth_bulk(bytes: &[u8]) -> Result<(), &'static str> {
    let mut controllers = CONTROLLERS.lock();
    let controller = controllers.iter_mut().find(|c| !c.bluetooth.is_empty()).ok_or("there's no Bluetooth controller")?;
    controller.bluetooth_bulk(bytes)
}

/// The vendor of the Bluetooth controller plugged in, or 0. (The desktop
/// asks as it draws: this doesn't wait for the drives, as [`bluetooth`]
/// does.)
pub fn bluetooth_vendor() -> u32 {
    BLUETOOTH_VENDOR.load(Ordering::Relaxed)
}

/// The Bluetooth controller plugged in, if any: its vendor and product
/// IDs, and its port ("10", or "3.2" behind a hub).
pub fn bluetooth() -> Option<(u16, u16, String)> {
    let controllers = CONTROLLERS.lock();
    controllers.iter().flat_map(|c| c.bluetooth.first()).next().map(|r| (r.vendor, r.product, r.place.name()))
}

/// Takes the items that `gone` picks out of `items`.
fn take_where<T>(items: &mut Vec<T>, gone: impl Fn(&T) -> bool) -> Vec<T> {
    let (taken, kept) = core::mem::take(items).into_iter().partition(|item| gone(item));
    *items = kept;
    taken
}

/// An interrupt endpoint's interval as the controller wants it: a power of
/// two of 125 µs units. The descriptor's `interval` is a power of two
/// already at high speed and up, and milliseconds below.
fn poll_interval(speed: u32, interval: u8) -> u32 {
    match speed {
        3.. => (interval.clamp(1, 16) - 1) as u32,
        _ => (31 - ((interval.max(1) as u32) * 8).leading_zeros()).clamp(3, 10),
    }
}

/// Asks the firmware to hand the controller over (it may have been
/// running the keyboard for the boot menu).
fn take_from_firmware(base: u64, capabilities: u32) {
    let mut offset = ((capabilities >> 16) & 0xFFFF) as u64 * 4;
    for _ in 0..32 {
        if offset == 0 {
            return;
        }
        let capability = base + offset;
        let header = read32(capability);
        if header & 0xFF == 1 {
            write32(capability, header | 1 << 24);
            wait(1000, || read32(capability) & (1 << 16) == 0);
            // No more system-management interrupts for USB.
            write32(capability + 4, 0xE000_0000);
            return;
        }
        let next = ((header >> 8) & 0xFF) as u64 * 4;
        offset = if next == 0 { 0 } else { offset + next };
    }
}

/// The keys down on a USB (or Bluetooth) keyboard.
pub struct Keys {
    /// Its last report, and the key held (for repeating it).
    last: [u8; 8],
    held: Option<(u8, u64)>,
}

impl Keys {
    pub const fn new() -> Keys {
        Keys { last: [0; 8], held: None }
    }

    /// A boot keyboard report: modifier bits, then up to six keys held. Each
    /// change becomes the PS/2 scancodes for it.
    pub fn report(&mut self, new: [u8; 8]) {
        const MODIFIERS: [&[u8]; 8] = [&[0x1D], &[0x2A], &[0x38], &[0xE0, 0x5B], &[0xE0, 0x1D], &[0x36], &[0xE0, 0x38], &[0xE0, 0x5C]];
        let old = self.last;
        for (bit, codes) in MODIFIERS.iter().enumerate() {
            let (was, is) = (old[0] & (1 << bit) != 0, new[0] & (1 << bit) != 0);
            if was != is {
                let mut bytes: Vec<u8> = codes.to_vec();
                if !is {
                    *bytes.last_mut().unwrap() |= 0x80;
                }
                keyboard::inject_scancodes(&bytes);
            }
        }
        // Released keys, then pressed ones.
        for &usage in old[2..].iter().filter(|&&u| u > 3 && !new[2..].contains(&u)) {
            let (codes, extended) = scancode(usage);
            if let Some(&last) = codes.last() {
                let mut bytes: Vec<u8> = if extended { alloc::vec![0xE0] } else { Vec::new() };
                bytes.push(last | 0x80);
                keyboard::inject_scancodes(&bytes);
            }
            if self.held.is_some_and(|(held, _)| held == usage) {
                self.held = None;
            }
        }
        for &usage in new[2..].iter().filter(|&&u| u > 3 && !old[2..].contains(&u)) {
            keyboard::inject_scancodes(scancode(usage).0);
            self.held = Some((usage, interrupts::ticks() + interrupts::TIMER_HZ * keyboard::REPEAT_DELAY_MS as u64 / 1000));
        }
        self.last = new;
    }

    /// Whether a key is held that repeats.
    pub fn holding(&self) -> bool {
        self.held.is_some()
    }

    /// Repeats a key that's held, as PS/2 keyboards do by themselves.
    pub fn repeat(&mut self) {
        let now = interrupts::ticks();
        if let Some((usage, at)) = self.held
            && now >= at
        {
            keyboard::inject_scancodes(scancode(usage).0);
            self.held = Some((usage, now + interrupts::TIMER_HZ / keyboard::REPEAT_RATE as u64));
        }
    }
}

/// The PS/2 (set 1) scancode for a USB keyboard usage, and whether it's an
/// extended (0xE0) one.
fn scancode(usage: u8) -> (&'static [u8], bool) {
    const LETTERS: [u8; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14,
        0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    static SINGLE: [[u8; 1]; 0x100] = {
        let mut table = [[0u8; 1]; 0x100];
        let mut i = 0;
        while i < 26 {
            table[0x04 + i][0] = LETTERS[i];
            i += 1;
        }
        let mut d = 0;
        while d < 10 {
            table[0x1E + d][0] = 0x02 + d as u8;
            d += 1;
        }
        let others: [(usize, u8); 22] = [
            (0x28, 0x1C), (0x29, 0x01), (0x2A, 0x0E), (0x2B, 0x0F), (0x2C, 0x39), (0x2D, 0x0C), (0x2E, 0x0D), (0x2F, 0x1A),
            (0x30, 0x1B), (0x31, 0x2B), (0x32, 0x2B), (0x33, 0x27), (0x34, 0x28), (0x35, 0x29), (0x36, 0x33), (0x37, 0x34),
            (0x38, 0x35), (0x39, 0x3A), (0x3B, 0x3C), (0x3D, 0x3E), (0x44, 0x57), (0x45, 0x58),
        ];
        let mut o = 0;
        while o < others.len() {
            table[others[o].0][0] = others[o].1;
            o += 1;
        }
        // F1 to F10.
        let mut f = 0;
        while f < 10 {
            table[0x3A + f][0] = 0x3B + f as u8;
            f += 1;
        }
        table
    };
    static EXTENDED: [(u8, [u8; 2]); 11] = [
        (0x46, [0xE0, 0x37]), // Print Screen
        (0x49, [0xE0, 0x52]),
        (0x4A, [0xE0, 0x47]),
        (0x4B, [0xE0, 0x49]),
        (0x4C, [0xE0, 0x53]),
        (0x4D, [0xE0, 0x4F]),
        (0x4E, [0xE0, 0x51]),
        (0x4F, [0xE0, 0x4D]),
        (0x50, [0xE0, 0x4B]),
        (0x51, [0xE0, 0x50]),
        (0x52, [0xE0, 0x48]),
    ];
    if let Some((_, codes)) = EXTENDED.iter().find(|(u, _)| *u == usage) {
        return (codes, true);
    }
    match SINGLE[usage as usize][0] {
        0 => (&[], false),
        _ => (&SINGLE[usage as usize], false),
    }
}