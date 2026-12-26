//! The render node: what a Linux program's 3D driver (Mesa's `iris`) finds
//! behind `/dev/dri/renderD128`. It asks the kernel for buffers, address
//! spaces and contexts, and hands it batches of commands to run; the calls
//! are Linux's (`include/uapi/drm/drm.h`, and i915's in [`i915`]), the code
//! is Genesis's own.
//!
//! It answers as the `i915` driver does, not as the newer `xe`: see
//! docs/architecture.md for what Mesa does with each on this chip.
//!
//! Each program that opens the node is a client, with its own handles,
//! contexts and address spaces; none reaches another's, but for buffers and
//! fences it's given by a descriptor. A buffer is bound where the program
//! asks (its driver places everything itself, "softpin"), in page tables of
//! its own ([`crate::vm`]), when a batch first uses it. Batches run one
//! after another, each to its end before the call returns, so nothing is
//! ever left "busy".
//!
//! Every call is written down ([`Node::log`]): what was asked and what was
//! answered.
//!
//! What it needs from the kernel is [`Host`]; what runs the batches is
//! [`Runner`], and what the chip is comes from [`Facts`].

mod calls;
pub mod i915;
#[cfg(test)]
mod tests;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::Hardware;
use crate::ggtt::{self, PAGE};
use crate::info::{Fuses, Pci};
use crate::vm::{self, Vm};

/// Linux's error numbers.
pub type Errno = i32;
pub const EPERM: Errno = 1;
pub const ENOENT: Errno = 2;
pub const EIO: Errno = 5;
pub const EAGAIN: Errno = 11;
pub const ENOMEM: Errno = 12;
pub const EACCES: Errno = 13;
pub const EFAULT: Errno = 14;
pub const EEXIST: Errno = 17;
pub const ENODEV: Errno = 19;
pub const EINVAL: Errno = 22;
pub const ENOTTY: Errno = 25;
pub const ENOSPC: Errno = 28;
pub const E2BIG: Errno = 7;
pub const ETIME: Errno = 62;
pub const EOPNOTSUPP: Errno = 95;

/// What the node needs from the kernel, on behalf of the program calling.
pub trait Host {
    /// A buffer's memory. Two are equal if they're the same memory.
    type Memory: Clone + PartialEq;

    /// Copies from and to the program's memory.
    fn read(&mut self, address: u64, into: &mut [u8]) -> Result<(), Errno>;
    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Errno>;
    /// `bytes` of zeroed memory (a multiple of 4 KiB) that stays where it is
    /// for as long as the node keeps it.
    fn new_memory(&mut self, bytes: u64) -> Option<Self::Memory>;
    fn size(&self, memory: &Self::Memory) -> u64;
    /// The physical address of its page `page`.
    fn page(&mut self, memory: &Self::Memory, page: u64) -> Option<u64>;
    /// Copies from and to it, at `offset`.
    fn read_memory(&mut self, memory: &Self::Memory, offset: u64, into: &mut [u8]) -> bool;
    fn write_memory(&mut self, memory: &Self::Memory, offset: u64, from: &[u8]) -> bool;
    /// A new descriptor of the program's for it, and the memory behind a
    /// descriptor.
    fn share(&mut self, memory: &Self::Memory, close_on_exec: bool) -> Result<i32, Errno>;
    fn shared(&mut self, descriptor: i32) -> Option<Self::Memory>;
    /// The clock `CLOCK_MONOTONIC` is, in nanoseconds.
    fn nanos(&mut self) -> u64;
}

/// What the chip is, as the calls tell it.
#[derive(Clone, Copy, Debug)]
pub struct Facts {
    pub device: u16,
    pub revision: u8,
    pub fuses: Fuses,
    /// Which slices are there, and the EUs of a dual subslice, by bit.
    pub slice_mask: u8,
    pub eu_mask: u16,
    /// How fast the command streamer's timestamps count.
    pub timestamp_hz: u32,
    /// The GGTT's size.
    pub ggtt: u64,
    /// The memory programs' buffers may take.
    pub memory: u64,
}

impl Facts {
    /// Reads the fuses and clocks, waking the chip meanwhile.
    pub fn read(hw: &mut impl Hardware, pci: &Pci, memory: u64) -> Option<Facts> {
        use crate::regs::*;
        use crate::{forcewake, ids, info};
        let platform = ids::lookup(pci.device)?;
        forcewake::get_render_and_gt(hw).ok()?;
        let [slices, dss, eu_disable, video] = [SLICE_ENABLE, DSS_ENABLE, EU_DISABLE, VIDEO_DISABLE].map(|register| hw.read(register));
        let timestamp_hz = info::timestamp_hz(hw.read(CTC_MODE), hw.read(RPM_CONFIG0));
        forcewake::put_render_and_gt(hw);
        let mut eu_mask = 0;
        for pair in 0..8 {
            if eu_disable & 1 << pair == 0 {
                eu_mask |= 0b11 << (2 * pair);
            }
        }
        Some(Facts {
            device: pci.device,
            revision: pci.revision,
            fuses: info::fuses(&platform, slices, dss, eu_disable, video),
            slice_mask: slices as u8,
            eu_mask,
            timestamp_hz,
            ggtt: ggtt::size(pci.gmch_control),
            memory,
        })
    }
}

/// What runs the programs' batches ([`crate::engine::Driver`]), on a chip
/// it keeps awake.
pub trait Runner: Hardware {
    /// A new context for the engine of class `class` ([`i915::RENDER`] or
    /// [`i915::COPY`]), which sees memory through the page tables at
    /// `pml4`; its number.
    fn context(&mut self, class: u16, pml4: u64) -> Option<u32>;
    /// Runs the batch at `address` in the context `number`, to its end.
    /// Says what it did, or how it got stuck.
    fn run(&mut self, number: u32, address: u64) -> Result<String, String>;
    /// Ends the context `number`.
    fn end(&mut self, number: u32);
    /// Has the engines drop the translations they hold, so that pages
    /// unbound can be given back. `false` if that can't be known: then they
    /// must not be.
    fn forget(&mut self) -> bool;
}

/// A buffer ("GEM object").
struct Buffer<M> {
    memory: M,
    size: u64,
    /// Handles to it, in all clients.
    handles: u32,
    /// Where `mmap` of the node finds it: it's this many pages in.
    map_page: u64,
}

/// An address space, and the buffers bound in it.
struct Space {
    vm: Vm,
    /// By where they start: the buffer, and how many pages.
    bound: BTreeMap<u64, (u32, u64)>,
    /// Contexts and ids that hold it.
    holders: u32,
}

/// A fence programs share by handle: whether it's been signalled, and how
/// far, if it's a timeline.
#[derive(Default)]
struct Syncobj {
    signalled: bool,
    point: u64,
    handles: u32,
}

/// One program that has the node open.
struct Client {
    name: String,
    /// The program's number for each buffer, and for each fence.
    buffers: Handles,
    syncobjs: Handles,
    i915: i915::Client,
}

/// Small numbers a program knows things by.
struct Handles {
    by_handle: BTreeMap<u32, u32>,
}

impl Handles {
    fn new() -> Handles {
        Handles { by_handle: BTreeMap::new() }
    }

    /// The lowest number free, from 1.
    fn add(&mut self, id: u32) -> u32 {
        let handle = (1..).find(|handle| !self.by_handle.contains_key(handle)).expect("fewer than 4 billion handles");
        self.by_handle.insert(handle, id);
        handle
    }

    fn get(&self, handle: u32) -> Option<u32> {
        self.by_handle.get(&handle).copied()
    }

    fn of(&self, id: u32) -> Option<u32> {
        self.by_handle.iter().find(|(_, held)| **held == id).map(|(handle, _)| *handle)
    }
}

/// The most lines the log keeps.
const MOST_LINES: usize = 6000;
/// The most memory one buffer may have.
const MOST_BYTES: u64 = 1 << 30;
/// The most handles of a kind a program may have.
const MOST_HANDLES: usize = 65536;
/// Where the pages `mmap` finds buffers at start (as DRM's do, above any
/// 32-bit offset).
const FIRST_MAP_PAGE: u64 = 0x10_0000;

/// What a call came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(i32),
    Failed(Errno),
    /// Ask again when something's changed, or at this time (in
    /// [`Host::nanos`]'s clock) at the latest.
    Wait(u64),
}

pub struct Node<M> {
    pub facts: Facts,
    clients: BTreeMap<u32, Client>,
    buffers: BTreeMap<u32, Buffer<M>>,
    spaces: BTreeMap<u32, Space>,
    syncobjs: BTreeMap<u32, Syncobj>,
    next: u32,
    next_map_page: u64,
    /// What the buffers hold, in bytes.
    held: u64,
    log: VecDeque<String>,
    /// How often the last line came again, and how many lines were let go.
    repeats: u32,
    /// An engine didn't let go of its translations, or couldn't be reset:
    /// it may still reach any page it had, so none is given back any more.
    keeps_all: bool,
    let_go: u64,
}

/// A call's argument: what the program passed, and what goes back to it.
struct Argument<'a> {
    bytes: &'a mut [u8],
}

impl Argument<'_> {
    fn u32(&self, at: usize) -> u32 {
        u32_at(self.bytes, at)
    }

    fn u64(&self, at: usize) -> u64 {
        u64_at(self.bytes, at)
    }

    fn set_u32(&mut self, at: usize, value: u32) {
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn set_u64(&mut self, at: usize, value: u64) {
        self.bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u16_at(bytes, at) as u32 | (u16_at(bytes, at + 2) as u32) << 16
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u32_at(bytes, at) as u64 | (u32_at(bytes, at + 4) as u64) << 32
}

/// A program's bytes, copied: `count` of `each` bytes at `address`.
fn copy_in<H: Host>(host: &mut H, address: u64, count: usize, each: usize) -> Result<Vec<u8>, Errno> {
    let mut bytes = vec![0; count.checked_mul(each).filter(|&bytes| bytes <= 16 << 20).ok_or(EINVAL)?];
    if !bytes.is_empty() {
        host.read(address, &mut bytes)?;
    }
    Ok(bytes)
}

/// Where a thing's name is in [`calls`]: the call's number, and what it
/// answered, for the log.
struct Note {
    text: String,
}

impl Note {
    fn add(&mut self, text: &str) {
        self.text.push(' ');
        self.text.push_str(text);
    }
}

/// A call's request number, as Linux makes them: which way its argument
/// goes, how big it is, a letter for the driver and a number.
struct Request {
    number: u8,
    size: usize,
    into_kernel: bool,
    out_of_kernel: bool,
}

/// `Err` if it isn't a DRM call.
fn request(request: u32) -> Result<Request, Errno> {
    if request >> 8 & 0xFF != b'd' as u32 {
        return Err(ENOTTY);
    }
    Ok(Request {
        number: request as u8,
        size: (request >> 16 & 0x3FFF) as usize,
        into_kernel: request & 1 << 30 != 0,
        out_of_kernel: request & 1 << 31 != 0,
    })
}

type Answer = Result<Outcome, Errno>;
const DONE: Answer = Ok(Outcome::Done(0));

impl<M: Clone + PartialEq> Node<M> {
    pub fn new(facts: Facts) -> Node<M> {
        Node {
            facts,
            clients: BTreeMap::new(),
            buffers: BTreeMap::new(),
            spaces: BTreeMap::new(),
            syncobjs: BTreeMap::new(),
            next: 1,
            next_map_page: FIRST_MAP_PAGE,
            held: 0,
            log: VecDeque::new(),
            repeats: 0,
            keeps_all: false,
            let_go: 0,
        }
    }

    // The log.

    /// Writes `line` down, unless it's the same as the last. Returns whether
    /// it did.
    pub fn note(&mut self, line: String) -> bool {
        if self.log.back() == Some(&line) {
            self.repeats += 1;
            return false;
        }
        self.end_repeats();
        self.log.push_back(line);
        if self.log.len() > MOST_LINES {
            self.log.pop_front();
            self.let_go += 1;
        }
        true
    }

    fn end_repeats(&mut self) {
        if self.repeats > 0 {
            let again = format!("  (the last one {} more times)", self.repeats);
            self.repeats = 0;
            self.log.push_back(again);
        }
    }

    /// What's been asked and answered so far.
    pub fn log(&mut self) -> Vec<String> {
        self.end_repeats();
        let mut lines = Vec::new();
        if self.let_go > 0 {
            lines.push(format!("({} older lines let go)", self.let_go));
        }
        lines.extend(self.log.iter().cloned());
        lines
    }

    /// What there is now: clients, buffers, address spaces, fences, and the
    /// buffers' bytes.
    pub fn counts(&self) -> [u64; 5] {
        [self.clients.len() as u64, self.buffers.len() as u64, self.spaces.len() as u64, self.syncobjs.len() as u64, self.held]
    }

    fn new_id(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    // Clients.

    /// A program named `name` opens the node. Returns its number, for the
    /// other calls.
    pub fn open(&mut self, hw: &mut impl Runner, name: &str) -> Option<u32> {
        let space = self.new_space(hw)?;
        let id = self.new_id();
        self.clients.insert(id, Client { name: String::from(name), buffers: Handles::new(), syncobjs: Handles::new(), i915: i915::Client::new(space) });
        self.note(format!("{name}: opens the node (client {id})"));
        Some(id)
    }

    /// The program let go of it: so do all its things.
    pub fn close(&mut self, hw: &mut impl Runner, client: u32) {
        let Some(gone) = self.clients.remove(&client) else { return };
        for running in gone.i915.running() {
            hw.end(running);
        }
        for space in gone.i915.spaces_held() {
            self.release_space(hw, space);
        }
        for &buffer in gone.buffers.by_handle.values() {
            self.release_buffer(buffer);
        }
        for &syncobj in gone.syncobjs.by_handle.values() {
            self.release_syncobj(syncobj);
        }
        let [clients, buffers, spaces, ..] = self.counts();
        self.note(format!("{}: closes the node (client {client}; left: {clients} clients, {buffers} buffers, {spaces} address spaces)", gone.name));
    }

    fn client(&mut self, client: u32) -> &mut Client {
        self.clients.get_mut(&client).expect("a client that has the node open")
    }

    // Address spaces.

    fn new_space(&mut self, hw: &mut impl Runner) -> Option<u32> {
        let vm = Vm::new(hw)?;
        let id = self.new_id();
        self.spaces.insert(id, Space { vm, bound: BTreeMap::new(), holders: 1 });
        Some(id)
    }

    /// Has the engines forget what they know of the address spaces, before
    /// any page that was in one is given back.
    fn forget(&mut self, hw: &mut impl Runner) {
        if !self.keeps_all && !hw.forget() {
            self.keeps_all = true;
            self.note(String::from("the GPU didn't let go of its translations: no memory it had is given back from here on"));
        }
        if !self.keeps_all {
            for space in self.spaces.values_mut() {
                space.vm.give_back(hw);
            }
        }
    }

    /// One holder less of the space `id`; contexts that ran in it must have
    /// been ended.
    fn release_space(&mut self, hw: &mut impl Runner, id: u32) {
        let Some(space) = self.spaces.get_mut(&id) else { return };
        space.holders -= 1;
        if space.holders == 0
            && let Some(space) = self.spaces.remove(&id)
        {
            self.forget(hw);
            if !self.keeps_all {
                space.vm.free(hw);
            }
        }
    }

    /// Binds `buffer` at `address` in the space `id`, if it isn't there
    /// already. What was there goes: a program's driver places its buffers
    /// itself, and knows what it's done with; but not one of `keep`, which
    /// the same batch uses.
    fn bind<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, id: u32, buffer: u32, address: u64, keep: &[(u64, u32)]) -> Result<(), Errno> {
        let held = self.buffers.get(&buffer).ok_or(ENOENT)?;
        let pages = held.size / PAGE;
        let space = self.spaces.get_mut(&id).ok_or(ENOENT)?;
        if space.bound.get(&address) == Some(&(buffer, pages)) {
            return Ok(());
        }
        let end = address.checked_add(held.size).filter(|&end| end <= vm::TOP && address % PAGE == 0).ok_or(EINVAL)?;
        // Those that overlap it (the last that starts before it, and those
        // that start in it), and itself, bound elsewhere.
        let in_the_way: Vec<(u64, u32, u64)> = space
            .bound
            .iter()
            .filter(|&(&at, &(other, count))| other == buffer || (at < end && address < at + count * PAGE))
            .map(|(&at, &(other, count))| (at, other, count))
            .collect();
        for (at, other, count) in in_the_way {
            if other != buffer && keep.contains(&(at, other)) {
                return Err(ENOSPC);
            }
            space.vm.unbind(hw, at, count);
            space.bound.remove(&at);
        }
        let mut frames = Vec::with_capacity(pages as usize);
        for page in 0..pages {
            frames.push(host.page(&held.memory, page).ok_or(ENOMEM)?);
        }
        // Write-back: the processor's caches and the GPU's see each other's
        // writes on these chips.
        let bound = space.vm.bind(hw, address, &frames, crate::ppgtt::WRITE_BACK);
        if let Err(problem) = bound {
            space.vm.unbind(hw, address, pages);
            return Err(match problem {
                vm::Problem::NoMemory => ENOMEM,
                _ => EINVAL,
            });
        }
        space.bound.insert(address, (buffer, pages));
        Ok(())
    }

    // Buffers.

    /// A new buffer of `size` bytes, made whole pages. Returns the client's
    /// handle for it, and its size.
    fn new_buffer<H: Host<Memory = M>>(&mut self, host: &mut H, client: u32, size: u64) -> Result<(u32, u64), Errno> {
        if size == 0 {
            return Err(EINVAL);
        }
        let size = size.checked_next_multiple_of(PAGE).filter(|&size| size <= MOST_BYTES).ok_or(E2BIG)?;
        if self.held + size > self.facts.memory {
            return Err(ENOMEM);
        }
        let memory = host.new_memory(size).ok_or(ENOMEM)?;
        Ok((self.add_buffer(client, memory, size)?, size))
    }

    /// Gives `client` a handle to `memory`: the one it has, if it has one.
    fn add_buffer(&mut self, client: u32, memory: M, size: u64) -> Result<u32, Errno> {
        let id = match self.buffers.iter().find(|(_, buffer)| buffer.memory == memory) {
            Some((&id, _)) => id,
            None => {
                let id = self.new_id();
                let map_page = self.next_map_page;
                // (A page between them, so running off the end of one isn't
                // the next.)
                self.next_map_page += size / PAGE + 1;
                self.held += size;
                self.buffers.insert(id, Buffer { memory, size, handles: 0, map_page });
                id
            }
        };
        let handles = &mut self.client(client).buffers;
        if let Some(handle) = handles.of(id) {
            return Ok(handle);
        }
        if handles.by_handle.len() >= MOST_HANDLES {
            if self.buffers[&id].handles == 0 {
                self.drop_buffer(id);
            }
            return Err(ENOSPC);
        }
        let handle = handles.add(id);
        if let Some(buffer) = self.buffers.get_mut(&id) {
            buffer.handles += 1;
        }
        Ok(handle)
    }

    fn release_buffer(&mut self, id: u32) {
        if let Some(buffer) = self.buffers.get_mut(&id) {
            buffer.handles -= 1;
            if buffer.handles == 0 {
                self.drop_buffer(id);
            }
        }
    }

    fn drop_buffer(&mut self, id: u32) {
        debug_assert!(self.spaces.values().all(|space| space.bound.values().all(|&(bound, _)| bound != id)));
        if let Some(buffer) = self.buffers.remove(&id) {
            self.held -= buffer.size;
            if self.keeps_all {
                core::mem::forget(buffer.memory);
            }
        }
    }

    /// The program closes `handle`: the buffer leaves its address spaces
    /// (nothing is running in them), and goes if this was the last handle.
    fn close_buffer(&mut self, hw: &mut impl Runner, client: u32, handle: u32) -> Result<(), Errno> {
        let holder = self.client(client);
        let id = holder.buffers.by_handle.remove(&handle).ok_or(EINVAL)?;
        let mut was_bound = false;
        for space in holder.i915.spaces_held() {
            let Some(space) = self.spaces.get_mut(&space) else { continue };
            let there: Vec<(u64, u64)> = space.bound.iter().filter(|(_, (bound, _))| *bound == id).map(|(&at, &(_, pages))| (at, pages)).collect();
            for (at, pages) in there {
                space.vm.unbind(hw, at, pages);
                space.bound.remove(&at);
                was_bound = true;
            }
        }
        if was_bound {
            self.forget(hw);
        }
        self.release_buffer(id);
        Ok(())
    }

    fn buffer(&mut self, client: u32, handle: u32) -> Result<(u32, &Buffer<M>), Errno> {
        let id = self.client(client).buffers.get(handle).ok_or(ENOENT)?;
        self.buffers.get(&id).map(|buffer| (id, buffer)).ok_or(ENOENT)
    }

    /// `mmap` of the node: the memory at `offset`, if `client` was told it's
    /// there, and which of its pages that is. `len` bytes must be in it.
    pub fn mapping(&mut self, client: u32, offset: u64, len: u64) -> Result<(M, u64), Errno> {
        let page = offset / PAGE;
        let (&id, buffer) = self.buffers.iter().find(|(_, buffer)| (buffer.map_page..buffer.map_page + buffer.size / PAGE).contains(&page)).ok_or(EINVAL)?;
        let from = page - buffer.map_page;
        if offset % PAGE != 0 || from * PAGE + len > buffer.size {
            return Err(EINVAL);
        }
        let memory = buffer.memory.clone();
        // (Knowing where another program's buffer is isn't enough.)
        if self.client(client).buffers.of(id).is_none() {
            return Err(EACCES);
        }
        Ok((memory, from))
    }

    // Fences.

    fn new_syncobj(&mut self, client: u32, signalled: bool) -> Result<u32, Errno> {
        if self.client(client).syncobjs.by_handle.len() >= MOST_HANDLES {
            return Err(ENOSPC);
        }
        let id = self.new_id();
        self.syncobjs.insert(id, Syncobj { signalled, point: 0, handles: 1 });
        Ok(self.client(client).syncobjs.add(id))
    }

    fn release_syncobj(&mut self, id: u32) {
        if let Some(syncobj) = self.syncobjs.get_mut(&id) {
            syncobj.handles -= 1;
            if syncobj.handles == 0 {
                self.syncobjs.remove(&id);
            }
        }
    }

    fn syncobj(&mut self, client: u32, handle: u32) -> Result<&mut Syncobj, Errno> {
        let id = self.client(client).syncobjs.get(handle).ok_or(ENOENT)?;
        self.syncobjs.get_mut(&id).ok_or(ENOENT)
    }

    // Calls.

    /// The call `number` with its argument at `address`, by `client`.
    /// Returns what it came to, and the log's line for it, if that's new.
    pub fn call<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, number: u32, address: u64) -> (Outcome, Option<String>) {
        let mut note = Note { text: String::new() };
        let outcome = self.dispatch(hw, host, client, number, address, &mut note).unwrap_or_else(Outcome::Failed);
        let answer = match outcome {
            // (It'll be asked again: that isn't worth a line each time.)
            Outcome::Wait(_) => return (outcome, None),
            Outcome::Done(0) => String::new(),
            Outcome::Done(value) => format!(" = {value}"),
            Outcome::Failed(errno) => format!(" = {}", error_name(errno)),
        };
        let line = format!("{}: {}{}{answer}", self.client(client).name, calls::name(number as u8), note.text);
        (outcome, self.note(line.clone()).then_some(line))
    }

    fn dispatch<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, number: u32, address: u64, note: &mut Note) -> Answer {
        let request = request(number)?;
        // As Linux does: the argument is as big as the program or the call
        // has it, whichever is more, zeros where the program's is shorter;
        // and it goes back even if the call failed.
        let known = calls::size(request.number).ok_or(EINVAL)?;
        let mut bytes = vec![0; request.size.max(known)];
        if request.into_kernel {
            host.read(address, &mut bytes[..request.size])?;
        }
        let mut argument = Argument { bytes: &mut bytes };
        let answer = match request.number {
            calls::DRIVER_FIRST..calls::DRIVER_END => self.i915_call(hw, host, client, request.number - calls::DRIVER_FIRST, &mut argument, note),
            _ => self.core_call(hw, host, client, request.number, &mut argument, note),
        };
        if request.out_of_kernel && !matches!(answer, Ok(Outcome::Wait(_))) {
            host.write(address, &bytes[..request.size])?;
        }
        answer
    }

    /// DRM's own calls, the same whatever the driver.
    fn core_call<H: Host<Memory = M>>(&mut self, hw: &mut impl Runner, host: &mut H, client: u32, number: u8, argument: &mut Argument, note: &mut Note) -> Answer {
        match number {
            calls::VERSION => {
                argument.set_u32(0, i915::VERSION.0);
                argument.set_u32(4, i915::VERSION.1);
                argument.set_u32(8, i915::VERSION.2);
                // Three texts: how much room there is, and where.
                for (at, text) in [(16, i915::NAME), (32, i915::DATE), (48, i915::DESCRIPTION)] {
                    let (room, to) = (argument.u64(at), argument.u64(at + 8));
                    if to != 0 && room != 0 {
                        host.write(to, &text.as_bytes()[..text.len().min(room as usize)])?;
                    }
                    argument.set_u64(at, text.len() as u64);
                }
                note.add(&format!("({} {}.{}.{})", i915::NAME, i915::VERSION.0, i915::VERSION.1, i915::VERSION.2));
                DONE
            }
            calls::GET_CAP => {
                let capability = argument.u64(0);
                // (Those about screens are left out: a render node has none.)
                let value = match capability {
                    calls::CAP_PRIME => 0b11,
                    calls::CAP_TIMESTAMP_MONOTONIC | calls::CAP_SYNCOBJ | calls::CAP_SYNCOBJ_TIMELINE => 1,
                    _ => {
                        note.add(&format!("{capability:#x}"));
                        return Err(EOPNOTSUPP);
                    }
                };
                argument.set_u64(8, value);
                note.add(&format!("{capability:#x}: {value}"));
                DONE
            }
            calls::GEM_CLOSE => {
                let handle = argument.u32(0);
                note.add(&format!("handle {handle}"));
                self.close_buffer(hw, client, handle)?;
                DONE
            }
            calls::PRIME_HANDLE_TO_FD => {
                let handle = argument.u32(0);
                note.add(&format!("handle {handle}"));
                const CLOSE_ON_EXEC: u32 = 0o2000000;
                let close_on_exec = argument.u32(4) & CLOSE_ON_EXEC != 0;
                let memory = self.buffer(client, handle)?.1.memory.clone();
                let descriptor = host.share(&memory, close_on_exec)?;
                argument.set_u32(8, descriptor as u32);
                note.add(&format!("-> descriptor {descriptor}"));
                DONE
            }
            calls::PRIME_FD_TO_HANDLE => {
                let descriptor = argument.u32(8) as i32;
                note.add(&format!("descriptor {descriptor}"));
                let memory = host.shared(descriptor).ok_or(EINVAL)?;
                let size = host.size(&memory);
                if size == 0 || size % PAGE != 0 || size > MOST_BYTES {
                    return Err(EINVAL);
                }
                let handle = self.add_buffer(client, memory, size)?;
                argument.set_u32(0, handle);
                note.add(&format!("-> handle {handle}, {}", bytes_text(size)));
                DONE
            }
            calls::SET_CLIENT_NAME => DONE,
            calls::SYNCOBJ_CREATE => {
                let flags = argument.u32(4);
                if flags & !1 != 0 {
                    return Err(EINVAL);
                }
                let handle = self.new_syncobj(client, flags & 1 != 0)?;
                argument.set_u32(0, handle);
                note.add(&format!("-> {handle}{}", if flags & 1 != 0 { ", signalled" } else { "" }));
                DONE
            }
            calls::SYNCOBJ_DESTROY => {
                let handle = argument.u32(0);
                note.add(&format!("{handle}"));
                let id = self.client(client).syncobjs.by_handle.remove(&handle).ok_or(EINVAL)?;
                self.release_syncobj(id);
                DONE
            }
            calls::SYNCOBJ_WAIT => self.wait(host, client, argument, None, note),
            calls::SYNCOBJ_TIMELINE_WAIT => {
                let points = argument.u64(8);
                self.wait(host, client, argument, Some(points), note)
            }
            calls::SYNCOBJ_RESET | calls::SYNCOBJ_SIGNAL => {
                let handles = self.syncobj_list(host, argument.u64(0), argument.u32(8))?;
                note.add(&format!("{handles:?}"));
                for &handle in &handles {
                    self.syncobj(client, handle)?;
                }
                for handle in handles {
                    let syncobj = self.syncobj(client, handle)?;
                    syncobj.signalled = number == calls::SYNCOBJ_SIGNAL;
                    syncobj.point = 0;
                }
                DONE
            }
            calls::SYNCOBJ_TIMELINE_SIGNAL | calls::SYNCOBJ_QUERY => {
                let (points_at, count) = (argument.u64(8), argument.u32(16));
                let handles = self.syncobj_list(host, argument.u64(0), count)?;
                let mut points = copy_in(host, points_at, count as usize, 8)?;
                note.add(&format!("{handles:?}"));
                for (handle, point) in handles.into_iter().zip(points.chunks_exact_mut(8)) {
                    let syncobj = self.syncobj(client, handle)?;
                    if number == calls::SYNCOBJ_QUERY {
                        point.copy_from_slice(&syncobj.point.to_le_bytes());
                    } else {
                        syncobj.signalled = true;
                        syncobj.point = syncobj.point.max(u64_at(point, 0));
                    }
                }
                if number == calls::SYNCOBJ_QUERY {
                    host.write(points_at, &points)?;
                }
                DONE
            }
            calls::SYNCOBJ_TRANSFER => {
                let (from, to) = (argument.u32(0), argument.u32(4));
                let (from_point, to_point) = (argument.u64(8), argument.u64(16));
                note.add(&format!("{from} at {from_point} -> {to} at {to_point}"));
                let source = self.syncobj(client, from)?;
                if !source.signalled || source.point < from_point {
                    return Err(EINVAL);
                }
                let target = self.syncobj(client, to)?;
                target.signalled = true;
                target.point = if to_point == 0 { 0 } else { target.point.max(to_point) };
                DONE
            }
            // Those only for who holds the screen, or old ones: Linux lets
            // nobody call them on a render node.
            calls::GET_UNIQUE | calls::GET_MAGIC | calls::GET_CLIENT | calls::GET_STATS | calls::SET_VERSION | calls::SET_CLIENT_CAP | calls::AUTH_MAGIC | calls::GEM_FLINK | calls::GEM_OPEN => Err(EACCES),
            calls::MODE_FIRST..=calls::MODE_LAST => Err(EACCES),
            // (Passing fences between programs by descriptor isn't there yet.)
            _ => Err(EINVAL),
        }
    }

    fn syncobj_list<H: Host<Memory = M>>(&mut self, host: &mut H, address: u64, count: u32) -> Result<Vec<u32>, Errno> {
        if count == 0 || count as usize > MOST_HANDLES {
            return Err(EINVAL);
        }
        let bytes = copy_in(host, address, count as usize, 4)?;
        Ok(bytes.chunks_exact(4).map(|handle| u32_at(handle, 0)).collect())
    }

    /// SYNCOBJ_WAIT, and SYNCOBJ_TIMELINE_WAIT with its `points`: until all
    /// or any are signalled. What a batch signals is signalled by the time
    /// its call returns, so one that isn't has nothing submitted for it.
    fn wait<H: Host<Memory = M>>(&mut self, host: &mut H, client: u32, argument: &mut Argument, points: Option<u64>, note: &mut Note) -> Answer {
        const WAIT_ALL: u32 = 1 << 0;
        const FOR_SUBMIT: u32 = 1 << 1;
        const AVAILABLE: u32 = 1 << 2;
        let shift = if points.is_some() { 8 } else { 0 };
        let until = argument.u64(8 + shift) as i64;
        let (count, flags) = (argument.u32(16 + shift), argument.u32(20 + shift));
        let handles = self.syncobj_list(host, argument.u64(0), count)?;
        let points = match points {
            Some(at) => copy_in(host, at, count as usize, 8)?.chunks_exact(8).map(|point| u64_at(point, 0)).collect(),
            None => vec![0; count as usize],
        };
        note.add(&format!("{handles:?}"));
        let mut first = None;
        let mut signalled = 0;
        for (n, (&handle, &point)) in handles.iter().zip(&points).enumerate() {
            let syncobj = self.syncobj(client, handle)?;
            if syncobj.signalled && syncobj.point >= point {
                signalled += 1;
                first = first.or(Some(n as u32));
            } else if flags & (FOR_SUBMIT | AVAILABLE) == 0 {
                return Err(EINVAL);
            }
        }
        if signalled == handles.len() || (flags & WAIT_ALL == 0 && signalled > 0) {
            argument.set_u32(24 + shift, first.unwrap_or(0));
            return DONE;
        }
        // (The time is CLOCK_MONOTONIC's, not how long.)
        if until <= host.nanos() as i64 {
            return Err(ETIME);
        }
        Ok(Outcome::Wait(until as u64))
    }
}

fn error_name(errno: Errno) -> String {
    let name = match errno {
        EPERM => "EPERM",
        ENOENT => "ENOENT",
        EIO => "EIO",
        E2BIG => "E2BIG",
        EAGAIN => "EAGAIN",
        ENOMEM => "ENOMEM",
        EACCES => "EACCES",
        EFAULT => "EFAULT",
        EEXIST => "EEXIST",
        ENODEV => "ENODEV",
        EINVAL => "EINVAL",
        ENOTTY => "ENOTTY",
        ENOSPC => "ENOSPC",
        ETIME => "ETIME",
        EOPNOTSUPP => "EOPNOTSUPP",
        _ => return format!("error {errno}"),
    };
    String::from(name)
}

fn bytes_text(bytes: u64) -> String {
    match bytes {
        0..0x10_0000 => format!("{} KiB", bytes >> 10),
        _ if bytes % 0x10_0000 == 0 => format!("{} MiB", bytes >> 20),
        _ => format!("{}.{} MiB", bytes >> 20, (bytes >> 10 & 1023) * 10 / 1024),
    }
}
