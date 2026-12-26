//! The graphics chip for Linux programs' 3D: `/dev/dri/renderD128`, the
//! render node Mesa's drivers open, and what they read about the chip in
//! /sys. What the calls do is in the `gpu` crate (`genesis_gpu::node`),
//! tested there; this gives it the program's memory, buffers to put its
//! pictures in, and descriptors.
//!
//! It isn't there unless `gpu node on` is typed: Mesa takes it as soon as
//! it sees it, and what answers now is the simulated chip (through the
//! driver that will run the real one's engines), which checks and counts a
//! program's commands but draws nothing. Without it Mesa draws
//! with the processor (llvmpipe), as before. `gpu calls` shows what
//! programs asked; each call goes to the serial port too.
//!
//! A buffer is shared memory (memfd.rs), so programs map it, and pass it to
//! one another, as they do that.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use common::layout::PAGE_SIZE;
use genesis_gpu::engine::Driver;
use genesis_gpu::ggtt::Room;
use genesis_gpu::info::Pci;
use genesis_gpu::node::{self, Facts, Host, Node, Outcome};
use genesis_gpu::sim::{Ram, Sim};

use super::memfd::SharedMemory;
use super::procfs::{self, Node as Made};
use super::{Errno, Pages, pipes};
use crate::files::OpenFile;
use crate::process::Process;
use crate::sync::Mutex;
use crate::{cpu, interrupts, memory, usercopy};

pub const FOLDER: &str = "/dev/dri";
pub const NODE: &str = "/dev/dri/renderD128";
/// Its name in /dev/dri.
pub const NAME: &str = "renderD128";
/// What `stat` says it is: DRM's major number, the first render node.
pub const DEVICE: u64 = 226 << 8 | 128;

/// What a buffer's memory is sealed against: its pages stay while the chip
/// may use them.
const SEALS: u32 = 1 | 2 | 4;

/// Whether programs see it.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// The chip and what programs have of it, once it's been turned on.
static CARD: Mutex<Option<Card>> = Mutex::new(None);
/// Clients that let go of the node, still to be told to it (whoever closes
/// a file may have, or wait for, any lock).
static GONE: Mutex<Vec<u32>> = Mutex::new(Vec::new());

struct Card {
    chip: Driver<Sim<Memory>>,
    node: Node<Buffer>,
    pci: Pci,
}

/// How long a program's batch may take. (The simulated chip has run it, or
/// given up on it, by the time it's asked.)
const TIMEOUT_US: u64 = 10_000;
/// Where in the GGTT the driver's own pages go: past what the firmware uses
/// on a real chip.
const ROOM_FROM: u64 = 512 << 20;

/// The computer's memory, as the simulated chip and the driver reach it.
struct Memory;

impl Ram for Memory {
    fn gpu_read(&mut self, address: u64, _: bool) -> u32 {
        self.read(address)
    }
    fn gpu_write(&mut self, address: u64, value: u32, _: bool) {
        self.write(address, value);
    }
    fn read(&mut self, address: u64) -> u32 {
        unsafe { (memory::phys_to_virt(address) as *const u32).read_volatile() }
    }
    fn write(&mut self, address: u64, value: u32) {
        unsafe { (memory::phys_to_virt(address) as *mut u32).write_volatile(value) }
    }
    // (The simulated chip is the processor, so nothing is out of its sight.)
    fn flush(&mut self, _: u64, _: usize) {}
    fn allocate(&mut self, pages: usize) -> Option<u64> {
        memory::allocate_contiguous(pages as u64)
    }
    fn free(&mut self, address: u64, pages: usize) {
        memory::free_contiguous(address, pages as u64);
    }
    fn micros(&mut self) -> u64 {
        cpu::cycles() / cpu::cycle_counter_mhz()
    }
}

#[derive(Clone)]
pub struct Buffer(Arc<SharedMemory>);

impl PartialEq for Buffer {
    fn eq(&self, other: &Buffer) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The program calling.
struct Program<'a> {
    process: &'a Process,
}

impl Host for Program<'_> {
    type Memory = Buffer;

    fn read(&mut self, address: u64, into: &mut [u8]) -> Result<(), node::Errno> {
        usercopy::read(address, into).map_err(|_| node::EFAULT)
    }
    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), node::Errno> {
        usercopy::write(address, from).map_err(|_| node::EFAULT)
    }
    fn new_memory(&mut self, bytes: u64) -> Option<Buffer> {
        let memory = SharedMemory::new(true);
        memory.resize(bytes).ok()?;
        memory.add_seals(SEALS);
        Some(Buffer(memory))
    }
    fn size(&self, memory: &Buffer) -> u64 {
        memory.0.size()
    }
    fn page(&mut self, memory: &Buffer, page: u64) -> Option<u64> {
        memory.0.frame_of(page)
    }
    fn read_memory(&mut self, memory: &Buffer, offset: u64, into: &mut [u8]) -> bool {
        memory.0.read_at(offset, into) == into.len()
    }
    fn write_memory(&mut self, memory: &Buffer, offset: u64, from: &[u8]) -> bool {
        memory.0.write_at(offset, from).is_ok_and(|count| count == from.len())
    }
    fn share(&mut self, memory: &Buffer, close_on_exec: bool) -> Result<i32, node::Errno> {
        const EMFILE: node::Errno = 24;
        let mut files = self.process.files.lock();
        let descriptor = files.add(OpenFile::Memory { memory: memory.0.clone(), position: 0 }).map_err(|_| EMFILE)?;
        files.set_close_on_exec(descriptor, close_on_exec);
        Ok(descriptor as i32)
    }
    fn shared(&mut self, descriptor: i32) -> Option<Buffer> {
        let file = super::file(self.process, u64::try_from(descriptor).ok()?).ok()?;
        let file = file.lock();
        match &*file {
            // Only memory that can't shrink: the chip's page tables will
            // have its pages.
            OpenFile::Memory { memory, .. } if memory.seals() & SEALS == SEALS => Some(Buffer(memory.clone())),
            _ => None,
        }
    }
    fn nanos(&mut self) -> u64 {
        interrupts::ticks() * (1_000_000_000 / interrupts::TIMER_HZ)
    }
}

/// A program's open render node.
pub struct Client {
    id: u32,
}

impl Drop for Client {
    fn drop(&mut self) {
        GONE.lock().push(self.id);
        settle();
    }
}

/// Tells the node who's let go of it. If someone's using it, they do this
/// once they're done.
fn settle() {
    while !GONE.lock().is_empty() {
        let Some(mut card) = CARD.try_lock() else { return };
        let gone = core::mem::take(&mut *GONE.lock());
        if let Some(card) = &mut *card {
            for client in gone {
                card.node.close(&mut card.chip, client);
            }
        }
    }
}

/// Does `f` with the node, if it's been turned on.
fn with_card<T>(f: impl FnOnce(&mut Card) -> T) -> Option<T> {
    let result = CARD.lock().as_mut().map(f);
    settle();
    result
}

/// Whether programs see it.
pub fn present() -> bool {
    SHOWN.load(Relaxed)
}

/// `gpu node on` and `off`, or (none) how it is. Those that have it open
/// keep it.
pub fn show(on: Option<bool>) -> Vec<String> {
    let mut lines = Vec::new();
    if on == Some(true) {
        let mut card = CARD.lock();
        if card.is_none() {
            let mut chip = Sim::with(Memory);
            let pci = chip.pci();
            // (Programs' buffers may take half of what memory there is.)
            let facts = Facts::read(&mut chip, &pci, memory::stats().total / 2);
            let mut said = Vec::new();
            let started = facts.and_then(|facts| Some((facts, Driver::start(chip, Room { from: ROOM_FROM, size: facts.ggtt }, &mut said).ok()?)));
            match started {
                Some((facts, mut chip)) => {
                    chip.timeout = TIMEOUT_US;
                    *card = Some(Card { chip, node: Node::new(facts), pci });
                }
                None => {
                    lines.push(String::from("The simulated chip's engines didn't start."));
                    lines.extend(said);
                }
            }
        }
        SHOWN.store(card.is_some(), Relaxed);
    }
    if on == Some(false) {
        SHOWN.store(false, Relaxed);
    }
    lines.push(String::from(if present() {
        "Linux programs see /dev/dri/renderD128, answered by a simulated Alder Lake-P. It checks what they'd have the GPU do and draws NOTHING: 3D programs show empty pictures till 'gpu node off'."
    } else {
        "Linux programs see no /dev/dri: they draw 3D with the processor. ('gpu node on' shows them a simulated GPU, to see what they'd ask of a real one.)"
    }));
    if let Some(errors) = with_card(|card| card.chip.chip.errors.clone()) {
        lines.extend(errors.into_iter().map(|wrong| format!("Genesis's own mistake, says the simulated chip: {wrong}")));
    }
    if let Some([clients, buffers, spaces, fences, bytes]) = with_card(|card| card.node.counts()) {
        lines.push(format!("Now: {clients} programs have it open, with {buffers} buffers ({} KiB), {spaces} address spaces and {fences} fences.", bytes / 1024));
    }
    lines
}

/// What programs have asked it: the last `most` lines.
pub fn calls(most: usize) -> Vec<String> {
    let lines = with_card(|card| card.node.log()).unwrap_or_default();
    let skipped = lines.len().saturating_sub(most);
    let mut shown = Vec::new();
    if skipped > 0 {
        shown.push(format!("({skipped} lines before these: 'gpu calls all' shows them)"));
    }
    shown.extend(lines.into_iter().skip(skipped));
    shown
}

/// A program named `name` opens the node.
pub fn open(name: &str) -> Result<OpenFile, Errno> {
    if !present() {
        return Err(super::ENOENT);
    }
    let id = with_card(|card| card.node.open(&mut card.chip, name)).flatten().ok_or(super::ENOMEM)?;
    Ok(OpenFile::RenderNode(Arc::new(Client { id })))
}

/// `ioctl` on the node, by `process` (whose place in the table is `slot`).
pub fn ioctl(client: &Client, process: &Process, slot: usize, request: u64, argument: u64) -> Result<u64, Errno> {
    loop {
        let (outcome, line) = with_card(|card| card.node.call(&mut card.chip, &mut Program { process }, client.id, request as u32, argument)).ok_or(super::ENODEV)?;
        if let Some(line) = line {
            crate::serial::write_fmt(format_args!("[gpu] {line}\n"));
        }
        match outcome {
            Outcome::Done(value) => return Ok(value as u64),
            Outcome::Failed(errno) => return Err(errno as Errno),
            // Another thread or program may signal it: looked at again a
            // little later, or when the time's up.
            Outcome::Wait(until) => {
                const AGAIN: u64 = 4;
                let until = (until / (1_000_000_000 / interrupts::TIMER_HZ)).saturating_add(1);
                let soon = pipes::deadline(Some(AGAIN)).unwrap_or(until);
                pipes::wait_for(slot, Some(until.min(soon)), |_| Ok(0))?;
            }
        }
    }
}

/// A buffer mapped: its pages, from where in the node `mmap` was told it is.
pub struct Mapped {
    buffer: Arc<SharedMemory>,
    /// The node's page that is the buffer's first.
    first: u64,
}

impl Pages for Mapped {
    fn share_page(&self, page: u64) -> Option<u64> {
        self.buffer.share_page(page.checked_sub(self.first)?)
    }
}

/// The buffer to map at `offset` of the node.
pub fn mapping(client: &Client, offset: u64, len: u64) -> Result<Arc<Mapped>, Errno> {
    let len = len.next_multiple_of(PAGE_SIZE);
    let (buffer, page) = with_card(|card| card.node.mapping(client.id, offset, len)).ok_or(super::ENODEV)?.map_err(|errno| errno as Errno)?;
    Ok(Arc::new(Mapped { buffer: buffer.0, first: offset / PAGE_SIZE - page }))
}

/// What's at `rest` in /sys about the chip: libdrm looks there for what a
/// device file is (`dev/char/226:128`), its PCI address and IDs.
pub fn sys(rest: &str) -> Option<Made> {
    if !present() {
        return None;
    }
    let folder = |names: &[(&str, bool)]| Made::Folder(names.iter().map(|&(name, is_dir)| procfs::listed(name, is_dir, false)).collect());
    let file = |text: String| Some(Made::File(text));
    if matches!(rest, "dev" | "dev/char" | "dev/char/226:128" | "devices/pci0000:00") {
        return Some(match rest {
            "dev" => folder(&[("char", true)]),
            "dev/char" => folder(&[("226:128", true)]),
            "devices/pci0000:00" => folder(&[("0000:00:02.0", true)]),
            _ => folder(&[("dev", false), ("device", true), ("uevent", false)]),
        });
    }
    match rest {
        "dev/char/226:128/dev" => return file(String::from("226:128\n")),
        "dev/char/226:128/uevent" => return file(format!("MAJOR=226\nMINOR=128\nDEVNAME=dri/{NAME}\nDEVTYPE=drm_minor\n")),
        _ => {}
    }
    // The device itself, by its PCI address or from its device file.
    let inner = ["dev/char/226:128/device", "devices/pci0000:00/0000:00:02.0"].iter().find_map(|at| rest.strip_prefix(at))?;
    let pci = with_card(|card| card.pci)?;
    match inner.trim_start_matches('/') {
        "" => Some(folder(&[
            ("class", false),
            ("device", false),
            ("drm", true),
            ("revision", false),
            ("subsystem", false),
            ("subsystem_device", false),
            ("subsystem_vendor", false),
            ("uevent", false),
            ("vendor", false),
        ])),
        "vendor" | "subsystem_vendor" => file(String::from("0x8086\n")),
        "device" | "subsystem_device" => file(format!("{:#06x}\n", pci.device)),
        "revision" => file(format!("{:#04x}\n", pci.revision)),
        "class" => file(String::from("0x030000\n")),
        "uevent" => file(format!("DRIVER=i915\nPCI_CLASS=30000\nPCI_ID=8086:{:04X}\nPCI_SLOT_NAME=0000:00:02.0\n", pci.device)),
        "subsystem" => Some(Made::Link(String::from("../../../bus/pci"))),
        "drm" => Some(folder(&[(NAME, true)])),
        _ => None,
    }
}
