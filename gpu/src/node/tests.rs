//! The render node with programs calling it, on the simulated chip.

use std::cell::RefCell;
use std::rc::Rc;

use super::calls::*;
use super::*;
use crate::commands::MI_BATCH_BUFFER_END;
use crate::engine::Driver;
use crate::ggtt::Room;
use crate::sim::{CachedRam, Ram, Sim};

/// The simulated memory, which the chip and the programs share.
#[derive(Clone)]
struct Shared(Rc<RefCell<CachedRam>>);

impl Ram for Shared {
    fn gpu_read(&mut self, address: u64, shared: bool) -> u32 {
        self.0.borrow_mut().gpu_read(address, shared)
    }
    fn gpu_write(&mut self, address: u64, value: u32, shared: bool) {
        self.0.borrow_mut().gpu_write(address, value, shared);
    }
    fn read(&mut self, address: u64) -> u32 {
        self.0.borrow_mut().read(address)
    }
    fn write(&mut self, address: u64, value: u32) {
        self.0.borrow_mut().write(address, value);
    }
    fn flush(&mut self, address: u64, bytes: usize) {
        self.0.borrow_mut().flush(address, bytes);
    }
    fn allocate(&mut self, pages: usize) -> Option<u64> {
        self.0.borrow_mut().allocate(pages)
    }
    fn free(&mut self, address: u64, pages: usize) {
        self.0.borrow_mut().free(address, pages);
    }
    fn micros(&mut self) -> u64 {
        self.0.borrow_mut().micros()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Memory {
    at: u64,
    size: u64,
}

/// A program: a little memory of its own, at PROGRAM, and descriptors.
struct Program {
    ram: Shared,
    memory: Vec<u8>,
    descriptors: Vec<Memory>,
}

const PROGRAM: u64 = 0x5000_0000;

impl Program {
    fn range(&self, address: u64, len: usize) -> Result<core::ops::Range<usize>, Errno> {
        let start = address.checked_sub(PROGRAM).ok_or(EFAULT)? as usize;
        let end = start.checked_add(len).filter(|&end| end <= self.memory.len()).ok_or(EFAULT)?;
        Ok(start..end)
    }
}

impl Host for Program {
    type Memory = Memory;

    fn read(&mut self, address: u64, into: &mut [u8]) -> Result<(), Errno> {
        let range = self.range(address, into.len())?;
        into.copy_from_slice(&self.memory[range]);
        Ok(())
    }
    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Errno> {
        let range = self.range(address, from.len())?;
        self.memory[range].copy_from_slice(from);
        Ok(())
    }
    fn new_memory(&mut self, bytes: u64) -> Option<Memory> {
        Some(Memory { at: self.ram.allocate((bytes / PAGE) as usize)?, size: bytes })
    }
    fn size(&self, memory: &Memory) -> u64 {
        memory.size
    }
    fn page(&mut self, memory: &Memory, page: u64) -> Option<u64> {
        (page * PAGE < memory.size).then(|| memory.at + page * PAGE)
    }
    fn read_memory(&mut self, memory: &Memory, offset: u64, into: &mut [u8]) -> bool {
        for (n, byte) in into.iter_mut().enumerate() {
            let at = memory.at + offset + n as u64;
            *byte = self.ram.read(at & !3).to_le_bytes()[(at & 3) as usize];
        }
        true
    }
    fn write_memory(&mut self, memory: &Memory, offset: u64, from: &[u8]) -> bool {
        for (n, &byte) in from.iter().enumerate() {
            let at = memory.at + offset + n as u64;
            let mut word = self.ram.read(at & !3).to_le_bytes();
            word[(at & 3) as usize] = byte;
            self.ram.write(at & !3, u32::from_le_bytes(word));
        }
        true
    }
    fn share(&mut self, memory: &Memory, _: bool) -> Result<i32, Errno> {
        self.descriptors.push(*memory);
        Ok(self.descriptors.len() as i32 + 2)
    }
    fn shared(&mut self, descriptor: i32) -> Option<Memory> {
        self.descriptors.get(usize::try_from(descriptor - 3).ok()?).copied()
    }
    fn nanos(&mut self) -> u64 {
        self.ram.micros() * 1000
    }
}

struct Computer {
    chip: Driver<Sim<Shared>>,
    node: Node<Memory>,
    program: Program,
}

/// The request number for `number` with `size` bytes both ways.
fn both_ways(number: u8, size: usize) -> u32 {
    3 << 30 | (size as u32) << 16 | (b'd' as u32) << 8 | number as u32
}

impl Computer {
    fn new() -> Computer {
        let ram = Shared(Rc::new(RefCell::new(CachedRam::new())));
        let mut sim = Sim::with(ram.clone());
        let pci = sim.pci();
        let facts = Facts::read(&mut sim, &pci, 1 << 30).unwrap();
        let mut lines = Vec::new();
        let room = Room { from: 512 << 20, size: facts.ggtt };
        let chip = Driver::start(sim, room, &mut lines).unwrap_or_else(|_| panic!("{lines:?}"));
        Computer { chip, node: Node::new(facts), program: Program { ram, memory: vec![0; 0x10000], descriptors: Vec::new() } }
    }

    fn open(&mut self) -> u32 {
        self.node.open(&mut self.chip, "test").unwrap()
    }

    /// The call `number` with `argument`, which comes back changed.
    fn ask(&mut self, client: u32, number: u8, argument: &mut [u8]) -> Outcome {
        self.program.memory[..argument.len()].copy_from_slice(argument);
        let (outcome, _) = self.node.call(&mut self.chip, &mut self.program, client, both_ways(number, argument.len()), PROGRAM);
        argument.copy_from_slice(&self.program.memory[..argument.len()]);
        outcome
    }

    fn i915(&mut self, client: u32, number: u8, argument: &mut [u8]) -> Outcome {
        self.ask(client, DRIVER_FIRST + number, argument)
    }

    /// GETPARAM's answer.
    fn parameter(&mut self, client: u32, which: u32) -> Result<i32, Errno> {
        let to = 0x100;
        let mut argument = pack(&[(which as u64, 8), (PROGRAM + to, 8)]);
        match self.i915(client, GETPARAM, &mut argument) {
            Outcome::Done(0) => Ok(u32_at(&self.program.memory, to as usize) as i32),
            Outcome::Failed(errno) => Err(errno),
            outcome => panic!("{outcome:?}"),
        }
    }

    /// A buffer with `dwords` in it; its handle.
    fn buffer(&mut self, client: u32, size: u64, dwords: &[u32]) -> u32 {
        let mut create = pack(&[(size, 8), (0, 8)]);
        assert_eq!(self.i915(client, GEM_CREATE, &mut create), Outcome::Done(0));
        let handle = u32_at(&create, 8);
        self.write(client, handle, 0, dwords);
        handle
    }

    fn write(&mut self, client: u32, handle: u32, offset: u64, dwords: &[u32]) {
        let bytes: Vec<u8> = dwords.iter().flat_map(|dword| dword.to_le_bytes()).collect();
        self.program.memory[0x1000..0x1000 + bytes.len()].copy_from_slice(&bytes);
        let mut pwrite = pack(&[(handle as u64, 8), (offset, 8), (bytes.len() as u64, 8), (PROGRAM + 0x1000, 8)]);
        assert_eq!(self.i915(client, GEM_PWRITE, &mut pwrite), Outcome::Done(0));
    }

    fn read(&mut self, client: u32, handle: u32, offset: u64) -> u32 {
        let mut pread = pack(&[(handle as u64, 8), (offset, 8), (4, 8), (PROGRAM + 0x1000, 8)]);
        assert_eq!(self.i915(client, GEM_PREAD, &mut pread), Outcome::Done(0));
        u32_at(&self.program.memory, 0x1000)
    }

    /// Runs the batch in the last of `buffers` (handle, address), in
    /// `context`, with `fences` (handle, wait or signal).
    fn execute(&mut self, client: u32, context: u32, buffers: &[(u32, u64)], fences: &[(u32, u32)]) -> Outcome {
        let mut objects = Vec::new();
        for &(handle, address) in buffers {
            objects.extend(pack(&[(handle as u64, 8), (0, 8), (0, 8), (address, 8), (1 << 4 | 1 << 3, 8), (0, 8), (0, 8)]));
        }
        self.program.memory[0x2000..0x2000 + objects.len()].copy_from_slice(&objects);
        let list: Vec<u8> = fences.iter().flat_map(|&(handle, flags)| pack(&[(handle as u64, 4), (flags as u64, 4)])).collect();
        self.program.memory[0x8000..0x8000 + list.len()].copy_from_slice(&list);
        let (fence_flag, fences_at) = if fences.is_empty() { (0, 0) } else { (1 << 19, PROGRAM + 0x8000) };
        let mut call = pack(&[
            (PROGRAM + 0x2000, 8),
            (buffers.len() as u64, 4),
            (0, 4),
            (0, 4),
            (0, 4),
            (0, 4),
            (fences.len() as u64, 4),
            (fences_at, 8),
            (1 | 1 << 11 | fence_flag, 8),
            (context as u64, 8),
            (0, 8),
        ]);
        self.i915(client, GEM_EXECBUFFER2, &mut call)
    }

    fn context(&mut self, client: u32) -> u32 {
        let mut create = pack(&[(0, 8)]);
        assert_eq!(self.i915(client, GEM_CONTEXT_CREATE, &mut create), Outcome::Done(0));
        u32_at(&create, 0)
    }

    fn syncobj(&mut self, client: u32) -> u32 {
        let mut create = pack(&[(0, 8)]);
        assert_eq!(self.ask(client, SYNCOBJ_CREATE, &mut create), Outcome::Done(0));
        u32_at(&create, 0)
    }

    fn wait(&mut self, client: u32, syncobj: u32, flags: u32) -> Outcome {
        self.program.memory[0x100..0x104].copy_from_slice(&syncobj.to_le_bytes());
        let mut wait = pack(&[(PROGRAM + 0x100, 8), (u64::MAX >> 1, 8), (1, 4), (flags as u64, 4), (0, 8), (0, 8)]);
        self.ask(client, SYNCOBJ_WAIT, &mut wait)
    }

    /// How many pages of memory are handed out, buffers' too.
    fn pages(&self) -> u32 {
        let ram = self.program.ram.0.borrow();
        ram.given - ram.freed
    }

    /// Nothing happened a real chip would have gone wrong on.
    fn nothing_wrong(&self) {
        assert!(self.chip.chip.errors.is_empty(), "{:#?}", self.chip.chip.errors);
        assert!(self.program.ram.0.borrow().errors.is_empty(), "{:#?}", self.program.ram.0.borrow().errors);
    }

    fn log(&mut self) -> String {
        self.node.log().join("\n")
    }
}

/// Values one after another, each of so many bytes.
fn pack(values: &[(u64, usize)]) -> Vec<u8> {
    values.iter().flat_map(|&(value, bytes)| value.to_le_bytes()[..bytes].to_vec()).collect()
}

const STORE: u32 = 0x20 << 23 | 2;
const JUMP: u32 = 0x31 << 23 | 1 << 8 | 1;

#[test]
fn says_what_the_chip_is() {
    let mut computer = Computer::new();
    let client = computer.open();
    // Its name, and how long it is when there's no room for it.
    let mut version = pack(&[(0, 16), (2, 8), (PROGRAM + 0x100, 8), (0, 8), (0, 8), (0, 8), (0, 8)].map(|(value, bytes)| (value, bytes.min(8))));
    version.splice(8..8, [0; 8]);
    assert_eq!(computer.ask(client, VERSION, &mut version), Outcome::Done(0));
    assert_eq!((u32_at(&version, 0), u64_at(&version, 16)), (1, 4));
    assert_eq!(&computer.program.memory[0x100..0x103], b"i9\0");
    assert_eq!(computer.parameter(client, 4), Ok(0x46A3));
    assert_eq!(computer.parameter(client, 32), Ok(0x0C));
    assert_eq!(computer.parameter(client, 33), Ok(4));
    assert_eq!(computer.parameter(client, 34), Ok(64));
    assert_eq!(computer.parameter(client, 51), Ok(19_200_000));
    assert_eq!(computer.parameter(client, 1), Err(ENODEV));
    assert_eq!(computer.parameter(client, 999), Err(EINVAL));

    // The topology: first how long it is, then what it is.
    let item = |room: u64| pack(&[(1, 8), (room, 4), (0, 4), (PROGRAM + 0x300, 8)]);
    let mut query = pack(&[(1, 8), (PROGRAM + 0x200, 8)]);
    computer.program.memory[0x200..0x218].copy_from_slice(&item(0));
    assert_eq!(computer.i915(client, QUERY, &mut query), Outcome::Done(0));
    assert_eq!(u32_at(&computer.program.memory, 0x208), 30);
    computer.program.memory[0x200..0x218].copy_from_slice(&item(30));
    assert_eq!(computer.i915(client, QUERY, &mut query), Outcome::Done(0));
    let topology = &computer.program.memory[0x300..0x31E];
    // One slice, four of six dual subslices, all 16 EUs in each.
    assert_eq!(topology[16..], [1, 0x0F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    // Too little room, and a question this chip has no answer to.
    computer.program.memory[0x200..0x218].copy_from_slice(&item(8));
    assert_eq!(computer.i915(client, QUERY, &mut query), Outcome::Done(0));
    assert_eq!(u32_at(&computer.program.memory, 0x208) as i32, -EINVAL);
    let log = computer.log();
    assert!(log.contains("test: I915_GETPARAM CHIPSET_ID 0x46a3"), "{log}");
    assert!(log.contains("test: I915_QUERY TOPOLOGY_INFO 30 bytes needed"), "{log}");
}

#[test]
fn runs_a_batch() {
    let mut computer = Computer::new();
    let before = computer.pages();
    let client = computer.open();
    let context = computer.context(client);
    let target = computer.buffer(client, 4096, &[]);
    let (at, batch_at) = (0xFFFF_8000_1234_5000u64, 0x10_0000);
    let low = at as u32;
    let high = (at >> 32) as u32 & 0xFFFF;
    // A store, a register's way to memory, then a second batch it calls.
    let batch = computer.buffer(
        client,
        8192,
        &[STORE, low, high, 0x1234, 0x22 << 23 | 1, 0x2600, 77, 0x24 << 23 | 2, 0x2600, low + 4, high, JUMP | 1 << 22, batch_at as u32 + 4096, 0, STORE, low + 8, high, 9, MI_BATCH_BUFFER_END, 0],
    );
    computer.write(client, batch, 4096, &[0x7A00_0004, 1 << 14, low + 16, high, 0xAAAA, 0xBBBB, MI_BATCH_BUFFER_END, 0]);
    let fence = computer.syncobj(client);
    assert_eq!(computer.wait(client, fence, 0), Outcome::Failed(EINVAL));
    assert!(matches!(computer.wait(client, fence, 2), Outcome::Wait(_)));
    assert_eq!(computer.execute(client, context, &[(target, at), (batch, batch_at)], &[(fence, 2)]), Outcome::Done(0));
    let log = computer.log();
    assert_eq!([0, 4, 8, 16, 20].map(|offset| computer.read(client, target, offset)), [0x1234, 77, 9, 0xAAAA, 0xBBBB], "{log}");
    assert_eq!(computer.wait(client, fence, 0), Outcome::Done(0));
    assert!(log.contains("ran: 8 commands (2 MI_BATCH_BUFFER_END, 2 MI_STORE_DATA_IMM,"), "{log}");
    // Closing it gives everything back (but the buffers' own pages, which
    // the tests' program never does).
    computer.node.close(&mut computer.chip, client);
    assert_eq!(computer.node.counts(), [0; 5]);
    assert_eq!(computer.pages() - before, 1 + 2);
    computer.nothing_wrong();
}

#[test]
fn a_context_keeps_its_state_between_batches() {
    let mut computer = Computer::new();
    let client = computer.open();
    let (one, other) = (computer.context(client), computer.context(client));
    let target = computer.buffer(client, 4096, &[]);
    // 0x7010 is a register programs' batches may set.
    let set = computer.buffer(client, 4096, &[0x22 << 23 | 1, 0x7010, 0x40_0040, MI_BATCH_BUFFER_END]);
    let get = computer.buffer(client, 4096, &[0x24 << 23 | 2, 0x7010, 0x20_0000, 0, MI_BATCH_BUFFER_END, 0]);
    computer.execute(client, one, &[(set, 0x10_0000)], &[]);
    for (context, value) in [(other, 0), (one, 0x40)] {
        assert_eq!(computer.execute(client, context, &[(target, 0x20_0000), (get, 0x10_0000)], &[]), Outcome::Done(0));
        assert_eq!(computer.read(client, target, 0), value, "{}", computer.log());
    }
    // Its address space stays, now that it's been used.
    let mut space = pack(&[(0, 8), (0, 8)]);
    assert_eq!(computer.i915(client, GEM_VM_CREATE, &mut space), Outcome::Done(0));
    let mut set = pack(&[(one as u64, 8), (9, 8), (u32_at(&space, 12) as u64, 8)]);
    assert_eq!(computer.i915(client, GEM_CONTEXT_SETPARAM, &mut set), Outcome::Failed(EINVAL));
    computer.nothing_wrong();
}

#[test]
fn nothing_is_given_back_once_a_reset_failed() {
    let mut computer = Computer::new();
    let client = computer.open();
    let batch = computer.buffer(client, 4096, &[MI_BATCH_BUFFER_END, 0]);
    computer.chip.chip.hang = true;
    computer.chip.chip.reset_dead = true;
    assert_eq!(computer.execute(client, 0, &[(batch, 0x10_0000)], &[]), Outcome::Done(0));
    assert!(computer.log().contains("restart the computer"), "{}", computer.log());
    let freed = computer.program.ram.0.borrow().freed;
    computer.node.close(&mut computer.chip, client);
    assert_eq!(computer.program.ram.0.borrow().freed, freed);
    computer.nothing_wrong();
}

#[test]
fn waits_for_a_register_as_mesa_does() {
    let mut computer = Computer::new();
    let client = computer.open();
    // From iris's first batch: 0x4208 set, to forget what's known of
    // compressed pictures, and a wait for it to be 0 again.
    let wait = 0x1C << 23 | 2 | 1 << 16 | 1 << 15 | 4 << 12;
    let batch = computer.buffer(client, 4096, &[0x22 << 23 | 1, 0x4208, 1, wait, 0, 0x4208, 0, MI_BATCH_BUFFER_END]);
    assert_eq!(computer.execute(client, 0, &[(batch, 0x10_0000)], &[]), Outcome::Done(0));
    assert!(!computer.log().contains("STUCK"), "{}", computer.log());
}

#[test]
fn a_buffer_moves_when_told_to() {
    let mut computer = Computer::new();
    let client = computer.open();
    let end = [MI_BATCH_BUFFER_END, 0];
    let (first, second) = (computer.buffer(client, 8192, &[]), computer.buffer(client, 4096, &[]));
    let batch = computer.buffer(client, 4096, &end);
    assert_eq!(computer.execute(client, 0, &[(first, 0x20_0000), (batch, 0x10_0000)], &[]), Outcome::Done(0));
    // The second takes the first's place; the first may be elsewhere next.
    assert_eq!(computer.execute(client, 0, &[(second, 0x20_1000), (batch, 0x10_0000)], &[]), Outcome::Done(0));
    assert_eq!(computer.execute(client, 0, &[(second, 0x20_1000), (first, 0x30_0000), (batch, 0x10_0000)], &[]), Outcome::Done(0));
    // But two of one batch can't be in the same place.
    assert_eq!(computer.execute(client, 0, &[(second, 0x30_1000), (first, 0x30_0000), (batch, 0x10_0000)], &[]), Outcome::Failed(ENOSPC));
    // Closed, it's gone from there: a batch that uses it is stuck.
    let store = computer.buffer(client, 4096, &[STORE, 0x30_0000, 0, 1, MI_BATCH_BUFFER_END, 0]);
    assert_eq!(computer.execute(client, 0, &[(first, 0x30_0000), (store, 0x40_0000)], &[]), Outcome::Done(0));
    assert!(!computer.log().contains("STUCK"));
    assert_eq!(computer.ask(client, GEM_CLOSE, &mut pack(&[(first as u64, 8)])), Outcome::Done(0));
    assert_eq!(computer.execute(client, 0, &[(store, 0x40_0000)], &[]), Outcome::Done(0));
    let log = computer.log();
    assert!(log.contains("STUCK: at 0x400000, MI_STORE_DATA_IMM reaches 0x300000, where nothing is bound"), "{log}");
}

#[test]
fn a_stuck_batch_costs_only_its_context() {
    let mut computer = Computer::new();
    computer.chip.chip.most_commands = 10_000;
    let client = computer.open();
    let (bad, good) = (computer.context(client), computer.context(client));
    // Asks to be told at once.
    let mut set = pack(&[(bad as u64, 8), (8, 8), (0, 8)]);
    assert_eq!(computer.i915(client, GEM_CONTEXT_SETPARAM, &mut set), Outcome::Done(0));
    let looping = computer.buffer(client, 4096, &[JUMP, 0x10_0000, 0, 0]);
    let garbage = computer.buffer(client, 4096, &[0xFFFF_FFFF, 0]);
    let fine = computer.buffer(client, 4096, &[MI_BATCH_BUFFER_END, 0]);
    assert_eq!(computer.execute(client, bad, &[(looping, 0x10_0000)], &[]), Outcome::Done(0));
    let mut stats = pack(&[(bad as u64, 8), (0, 8), (0, 8)]);
    assert_eq!(computer.i915(client, GET_RESET_STATS, &mut stats), Outcome::Done(0));
    assert_eq!(u32_at(&stats, 12), 1);
    assert_eq!(computer.execute(client, bad, &[(fine, 0x20_0000)], &[]), Outcome::Failed(EIO));
    assert_eq!(computer.execute(client, good, &[(garbage, 0x20_0000)], &[]), Outcome::Done(0));
    assert_eq!(computer.execute(client, good, &[(fine, 0x20_0000)], &[]), Outcome::Done(0));
    let log = computer.log();
    assert!(log.contains("STUCK: at 0x100000, the batch hasn't ended after"), "{log}");
    assert!(log.contains("STUCK: at 0x200000, 0xffffffff isn't a command"), "{log}");
}

#[test]
fn programs_reach_only_whats_theirs() {
    let mut computer = Computer::new();
    let (first, second) = (computer.open(), computer.open());
    let secret = computer.buffer(first, 8192, &[42]);
    let mut offset = pack(&[(secret as u64, 8), (0, 8), (2, 8), (0, 8)]);
    assert_eq!(computer.i915(first, GEM_MMAP_OFFSET, &mut offset), Outcome::Done(0));
    let at = u64_at(&offset, 8);
    let (memory, page) = computer.node.mapping(first, at + PAGE, PAGE).unwrap();
    assert_eq!((memory.size, page), (8192, 1));
    assert_eq!(computer.node.mapping(first, at + PAGE, 2 * PAGE), Err(EINVAL));
    assert_eq!(computer.node.mapping(second, at, PAGE), Err(EACCES));
    assert_eq!(computer.i915(second, GEM_WAIT, &mut pack(&[(secret as u64, 8), (0, 8)])), Outcome::Failed(ENOENT));

    // Given by a descriptor, it's theirs too: the same memory, and the same
    // handle each time.
    let mut share = pack(&[(secret as u64, 8), (0, 4)]);
    assert_eq!(computer.ask(first, PRIME_HANDLE_TO_FD, &mut share), Outcome::Done(0));
    let descriptor = u32_at(&share, 8);
    for _ in 0..2 {
        let mut take = pack(&[(0, 8), (descriptor as u64, 4)]);
        assert_eq!(computer.ask(second, PRIME_FD_TO_HANDLE, &mut take), Outcome::Done(0));
        assert_eq!(u32_at(&take, 0), 1);
    }
    assert_eq!(computer.read(second, 1, 0), 42);
    assert!(computer.node.mapping(second, at, PAGE).is_ok());
    // It stays when the first lets go of it.
    computer.node.close(&mut computer.chip, first);
    assert_eq!(computer.read(second, 1, 0), 42);
    computer.node.close(&mut computer.chip, second);
    assert_eq!(computer.node.counts(), [0; 5]);
}

#[test]
fn address_spaces_can_be_shared_by_contexts() {
    let mut computer = Computer::new();
    let client = computer.open();
    let mut space = pack(&[(0, 8), (0, 8)]);
    assert_eq!(computer.i915(client, GEM_VM_CREATE, &mut space), Outcome::Done(0));
    let space = u32_at(&space, 12);
    // A context with that space and a list of engines: none, copy, render.
    let engines = pack(&[(0, 8), (u32::MAX as u64, 4), (1, 4), (0, 4)]);
    computer.program.memory[0x400..0x414].copy_from_slice(&engines);
    let extension = |next: u64, which: u64, size: u64, value: u64| pack(&[(next, 8), (0, 8), (0, 8), (0, 8), (0, 4), (size, 4), (which, 8), (value, 8)]);
    computer.program.memory[0x500..0x538].copy_from_slice(&extension(PROGRAM + 0x600, 9, 0, space as u64));
    computer.program.memory[0x600..0x638].copy_from_slice(&extension(0, 0xA, 20, PROGRAM + 0x400));
    let mut create = pack(&[(1 << 32, 8), (PROGRAM + 0x500, 8)]);
    assert_eq!(computer.i915(client, GEM_CONTEXT_CREATE, &mut create), Outcome::Done(0));
    let context = u32_at(&create, 0);
    let batch = computer.buffer(client, 4096, &[MI_BATCH_BUFFER_END, 0]);
    // (`execute` asks for engine 1: here, the one that copies.)
    assert_eq!(computer.execute(client, context, &[(batch, 0x1000)], &[]), Outcome::Done(0));
    let log = computer.log();
    assert!(log.contains("ENGINES 0x50000400 (none, copy, render)"), "{log}");
    assert!(log.contains("context 1, copy, 1 buffers of 4 KiB, batch at 0x1000 ran"), "{log}");
    // The number can go before the context does.
    assert_eq!(computer.i915(client, GEM_VM_DESTROY, &mut pack(&[(0, 8), (0, 4), (space as u64, 4)])), Outcome::Done(0));
    assert_eq!(computer.execute(client, context, &[(batch, 0x1000)], &[]), Outcome::Done(0));
    computer.node.close(&mut computer.chip, client);
    assert_eq!(computer.node.counts(), [0; 5]);
}

#[test]
fn whatever_a_program_asks_nothing_breaks() {
    let mut computer = Computer::new();
    // A small random number generator (xorshift), so each run is the same.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    for _ in 0..40 {
        let clients = [computer.open(), computer.open()];
        for _ in 0..600 {
            // Memory with small numbers and addresses in it, as arguments
            // have; then any call, or most often one there is.
            for at in (0..0x800).step_by(8) {
                let value = match random(6) {
                    0 | 1 => random(4),
                    2 => PROGRAM + random(0x400) * 8,
                    3 => random(64) << 12,
                    4 => random(u64::MAX),
                    _ => random(8) << 32 | random(8),
                };
                computer.program.memory[at..at + 8].copy_from_slice(&value.to_le_bytes());
            }
            let number = match random(4) {
                0 => random(1 << 32) as u32,
                _ => both_ways(random(256) as u8, random(100) as usize),
            };
            let client = clients[random(2) as usize];
            computer.node.call(&mut computer.chip, &mut computer.program, client, number, PROGRAM + random(0x100) * 8);
            let _ = computer.node.mapping(client, random(1 << 33), random(1 << 16));
        }
        for client in clients {
            computer.node.close(&mut computer.chip, client);
        }
        assert_eq!(computer.node.counts(), [0; 5]);
    }
    computer.nothing_wrong();
}
