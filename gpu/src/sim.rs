//! A simulated Gen12 GPU for the tests. Its registers sleep unless their
//! forcewake domain is awake (reading 0 and dropping writes, as the real
//! chip does); masked registers, forcewake acknowledgements, ring stopping
//! and resets behave as i915 expects. Memory has a processor cache in front
//! of it, so a missing flush shows: the GPU reading what the processor
//! hasn't flushed, or the processor reading an old copy of what the GPU
//! wrote. And it has a blitter that takes a context through its execlist
//! submit queue, loads it from the context image (walking the image's
//! MI_LOAD_REGISTER_IMMs), and runs its ring: MI_NOOP, MI_STORE_DWORD_IMM,
//! MI_FLUSH_DW with a store, and XY_COLOR_BLT through the context's
//! 4-level page tables, writing the context status as it goes.

use std::collections::{BTreeMap, BTreeSet};

use crate::forcewake::{self, Domain};
use crate::info::Pci;
use crate::regs::*;
use crate::{Hardware, ggtt, ppgtt};

const BAR2: u64 = 0x40_0000_0000;
const STOLEN: u64 = 0x7C00_0000;

pub struct Sim {
    registers: BTreeMap<u32, u32>,
    ggtt: BTreeMap<u32, u64>,
    memory: BTreeMap<u64, u32>,
    /// What the processor's cache holds, by dword, and which lines in it
    /// the processor has changed.
    cache: BTreeMap<u64, u32>,
    dirty: BTreeSet<u64>,
    time: u64,
    next_page: u64,
    /// Forcewake domains whose acknowledgement is held back until the
    /// fallback bit is toggled.
    withheld: BTreeSet<u32>,
    csb_write: u32,
    /// Acknowledgements to hold back.
    pub forcewake_drops: u32,
    /// No acknowledgement ever comes.
    pub forcewake_dead: bool,
    /// Every register reads all ones.
    pub absent: bool,
    /// The blitter never takes the context.
    pub hang: bool,
    /// The blitter refuses XY_COLOR_BLT.
    pub reject_blits: bool,
    pub runs: u32,
    pub resets: u32,
    /// Pages given back.
    pub freed: u32,
    pub cache_errors: Vec<String>,
}

const MASKED: &[u32] = &[
    FORCEWAKE_GT,
    FORCEWAKE_RENDER,
    BLITTER_BASE + RING_MI_MODE,
    BLITTER_BASE + RING_MODE,
    BLITTER_BASE + RING_RESET_CTL,
    BLITTER_BASE + RING_CSB_POINTERS,
];

impl Sim {
    pub fn new() -> Sim {
        let mut sim = Sim {
            registers: BTreeMap::new(),
            ggtt: BTreeMap::new(),
            memory: BTreeMap::new(),
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
            time: 1_000,
            next_page: 0x1_0000_0000,
            withheld: BTreeSet::new(),
            csb_write: 0,
            forcewake_drops: 0,
            forcewake_dead: false,
            absent: false,
            hang: false,
            reject_blits: false,
            runs: 0,
            resets: 0,
            freed: 0,
            cache_errors: Vec::new(),
        };
        // The firmware's state: the display showing the start of stolen
        // memory, which the GGTT's first 64 MiB map.
        for (register, value) in [
            (RPM_CONFIG0, 2 << 3),
            (RP_STATE_CAP, 2 << 16 | 6 << 8 | 28),
            (SLICE_ENABLE, 1),
            (DSS_ENABLE, 0x0F),
            (EU_DISABLE, 0),
            (VIDEO_DISABLE, 0b1010),
            (PIPE_A_CONFIG, 1 << 31),
            (PIPE_A_SOURCE, 1919 << 16 | 1079),
            (PLANE_A_CONTROL, 1 << 31),
            (PLANE_A_STRIDE, 7680 / 64),
            (PLANE_A_SURFACE, 0),
        ] {
            sim.registers.insert(register, value);
        }
        for n in 0..(64 << 20) / ggtt::PAGE as u32 {
            sim.ggtt.insert(n, ggtt::entry(STOLEN + n as u64 * ggtt::PAGE));
        }
        sim
    }

    pub fn pci(&self) -> Pci {
        Pci { device: 0x46A3, revision: 0x0C, command: 0x7, bar0: 0x61_0200_0000, bar2: BAR2, gmch_control: 2 << 8 | 3 << 6, bdsm: STOLEN }
    }

    fn awake(&self, domain: Domain) -> bool {
        let request = match domain {
            Domain::Gt => FORCEWAKE_GT,
            Domain::Render => FORCEWAKE_RENDER,
            _ => return false,
        };
        self.registers.get(&request).copied().unwrap_or(0) & (FORCEWAKE_KERNEL | FORCEWAKE_KERNEL_FALLBACK) != 0
    }

    fn reachable(&self, register: u32) -> bool {
        // The forcewake registers themselves always answer.
        register == FORCEWAKE_GT || register == FORCEWAKE_RENDER || forcewake::domain_of(register).is_none_or(|domain| self.awake(domain))
    }

    fn raw(&self, register: u32) -> u32 {
        self.registers.get(&register).copied().unwrap_or(0)
    }

    // The GPU's side of memory.

    fn gpu_read(&mut self, address: u64) -> u32 {
        if self.dirty.contains(&(address / 64)) {
            self.cache_errors.push(format!("the GPU read {address:#x}, which the processor hadn't flushed"));
        }
        self.memory.get(&address).copied().unwrap_or(0)
    }

    fn gpu_write(&mut self, address: u64, value: u32) {
        self.memory.insert(address, value);
        if self.cache.contains_key(&address) {
            // The processor's copy is now old: reading it would be wrong.
            self.cache.insert(address, 0xBAD0_CAC3);
        }
    }

    fn translate_ggtt(&self, address: u64) -> Option<u64> {
        let entry = self.ggtt.get(&((address / ggtt::PAGE) as u32)).copied().unwrap_or(0);
        (entry & ggtt::PRESENT != 0).then(|| (entry & !0xFFF) + address % ggtt::PAGE)
    }

    /// Where `address` goes in the page tables at `pml4`, as the GPU walks
    /// them.
    pub fn walk(&mut self, pml4: u64, address: u64) -> Option<u64> {
        self.translate_ppgtt(pml4, address)
    }

    fn translate_ppgtt(&mut self, pml4: u64, address: u64) -> Option<u64> {
        let mut table = pml4;
        for (level, index) in ppgtt::indices(address).into_iter().enumerate() {
            let at = table + index as u64 * 8;
            let entry = self.gpu_read(at) as u64 | (self.gpu_read(at + 4) as u64) << 32;
            if entry & ppgtt::PRESENT == 0 || entry & ppgtt::WRITABLE == 0 {
                return None;
            }
            if level == 3 {
                // Pages must be uncached (PAT index 3), as the driver asks.
                assert_eq!(entry & (1 << 3 | 1 << 4 | 1 << 7), 1 << 3 | 1 << 4);
            }
            table = entry & 0x3FFF_FFFF_F000;
        }
        Some(table + address % ggtt::PAGE)
    }

    // The blitter.

    fn engine(&self, offset: u32) -> u32 {
        self.raw(BLITTER_BASE + offset)
    }

    fn set_engine(&mut self, offset: u32, value: u32) {
        self.registers.insert(BLITTER_BASE + offset, value);
    }

    fn status_page(&self) -> u64 {
        self.translate_ggtt(self.engine(RING_HWS_PGA) as u64).expect("the status page isn't in the GGTT")
    }

    fn context_status(&mut self, low: u32, high: u32) {
        self.csb_write = (self.csb_write + 1) % CSB_ENTRIES;
        let page = self.status_page();
        self.gpu_write(page + (STATUS_PAGE_CSB + 2 * self.csb_write) as u64 * 4, low);
        self.gpu_write(page + (STATUS_PAGE_CSB + 2 * self.csb_write + 1) as u64 * 4, high);
        self.gpu_write(page + STATUS_PAGE_CSB_WRITE as u64 * 4, self.csb_write);
    }

    fn error(&mut self, bits: u32, why: &str) {
        let esr = self.engine(RING_ESR);
        self.set_engine(RING_ESR, esr | bits);
        self.set_engine(RING_IPEHR, 0);
        eprintln!("the blitter stopped: {why}");
    }

    /// Runs what the execlist submit queue holds.
    fn submit(&mut self) {
        if self.hang {
            return;
        }
        let descriptor = self.engine(RING_EXECLIST_SQ) as u64 | (self.engine(RING_EXECLIST_SQ + 4) as u64) << 32;
        assert_eq!(self.engine(RING_EXECLIST_SQ + 8) | self.engine(RING_EXECLIST_SQ + 12), 0, "port 1 should be empty");
        assert_eq!(descriptor & 1, 1, "not valid");
        assert_eq!((descriptor >> 3) & 3, 3, "not 4-level addressing");
        assert_eq!((descriptor >> 61) & 7, COPY_ENGINE_CLASS as u64);
        assert!(self.engine(RING_MODE) & DISABLE_LEGACY_MODE != 0, "execlists aren't on");
        assert!(self.engine(RING_MI_MODE) & STOP_RING == 0, "the ring is stopped");
        let id = ((descriptor >> 37) & 0x7FF) as u32;
        let pointers = self.engine(RING_CSB_POINTERS);
        self.csb_write = pointers & 0xF;

        // Load the context: walk its image as the engine does.
        let image = self.translate_ggtt(descriptor & 0xFFFF_F000).expect("the context isn't in the GGTT");
        let state = image + ggtt::PAGE;
        let mut loaded = BTreeMap::new();
        let mut at = 0;
        loop {
            let dword = self.gpu_read(state + at * 4);
            at += 1;
            match dword >> 23 {
                0 => {}
                0x0A => break,
                0x22 => {
                    assert_eq!(dword & (1 << 19), 1 << 19, "registers not relative to the engine");
                    for _ in 0..((dword & 0xFF) + 1) / 2 {
                        let register = self.gpu_read(state + at * 4);
                        let value = self.gpu_read(state + at * 4 + 4);
                        assert_eq!(register & !0xFFF, BLITTER_BASE, "{register:#x} isn't the blitter's");
                        loaded.insert(register - BLITTER_BASE, value);
                        at += 2;
                    }
                }
                _ => panic!("the context image has {dword:#x} at dword {}", at - 1),
            }
            assert!(at < 1024, "the context image doesn't end");
        }
        let get = |offset: u32| loaded.get(&offset).copied().unwrap_or(0);
        assert_eq!(get(0x244) & 0x9, 0x9, "restore inhibit and no switching mid-command");
        assert_eq!(get(RING_CTL) & RING_VALID, RING_VALID);
        let size = (get(RING_CTL) & 0x1F_F000) + 4096;
        let (start, mut head, tail) = (get(RING_START), get(RING_HEAD), get(RING_TAIL));
        assert_eq!(tail % 8, 0, "the tail isn't a multiple of 8 bytes");
        let pml4 = (get(0x274) as u64) << 32 | get(0x270) as u64;
        self.runs += 1;
        self.context_status(1 | id << 15, 0x7FF << 15);

        let ring = |sim: &mut Sim, offset: u32| {
            let address = sim.translate_ggtt((start + offset % size) as u64).expect("the ring isn't in the GGTT");
            sim.gpu_read(address)
        };
        while head != tail {
            let command = ring(self, head);
            let length = match command >> 29 {
                0 => match (command >> 23) & 0x3F {
                    0x00 => 1,
                    0x20 => {
                        assert!(command & 1 << 22 != 0, "a store to the GGTT should say so");
                        let address = ring(self, head + 4) as u64 | (ring(self, head + 8) as u64) << 32;
                        let value = ring(self, head + 12);
                        let target = self.translate_ggtt(address).expect("store outside the GGTT");
                        self.gpu_write(target, value);
                        (command & 0xFF) + 2
                    }
                    0x26 => {
                        let address = ring(self, head + 4);
                        if (command >> 14) & 3 == 1 {
                            assert!(address & 4 != 0, "MI_FLUSH_DW's store should use the GGTT");
                            assert!(address & 1 << 5 == 0);
                            let target = self.translate_ggtt((address & !7) as u64).expect("store outside the GGTT");
                            let value = ring(self, head + 12);
                            self.gpu_write(target, value);
                        }
                        (command & 0x3F) + 2
                    }
                    opcode => {
                        self.error(1, &format!("MI opcode {opcode:#x}"));
                        return;
                    }
                },
                2 if (command >> 22) & 0x7F == 0x50 && !self.reject_blits => {
                    let [setup, top_left, bottom_right, low, high, color] = [4, 8, 12, 16, 20, 24].map(|n| ring(self, head + n));
                    assert_eq!(setup >> 24 & 3, 3, "32-bit pixels");
                    assert_eq!(setup >> 16 & 0xFF, 0xF0, "colour copy");
                    let pitch = (setup & 0xFFFF) as u64;
                    let address = low as u64 | (high as u64) << 32;
                    for y in (top_left >> 16)..(bottom_right >> 16) {
                        for x in (top_left & 0xFFFF)..(bottom_right & 0xFFFF) {
                            let at = address + y as u64 * pitch + x as u64 * 4;
                            let Some(target) = self.translate_ppgtt(pml4, at) else {
                                self.error(1 << 4, &format!("page fault at {at:#x}"));
                                return;
                            };
                            self.gpu_write(target, color);
                        }
                    }
                    (command & 0xFF) + 2
                }
                _ => {
                    self.error(1, &format!("command {command:#x}"));
                    return;
                }
            };
            head = (head + length * 4) % size;
        }
        self.set_engine(RING_HEAD, head);
        self.set_engine(RING_TAIL, tail);
        // Save the ring's state into the image, and say the context is done.
        self.gpu_write(state + crate::context::RING_HEAD as u64 * 4, head);
        self.context_status(0x7FF << 15, id << 15);
    }
}

impl Hardware for Sim {
    fn read(&mut self, offset: u32) -> u32 {
        if self.absent {
            return u32::MAX;
        }
        match offset {
            FORCEWAKE_ACK_GT | FORCEWAKE_ACK_RENDER => {
                let request = if offset == FORCEWAKE_ACK_GT { FORCEWAKE_GT } else { FORCEWAKE_RENDER };
                let mut ack = self.raw(request) & 0xFFFF;
                if self.forcewake_dead {
                    ack = 0;
                } else if self.withheld.contains(&request) {
                    ack &= !FORCEWAKE_KERNEL;
                }
                ack
            }
            GDRST => 0,
            RPSTAT1 => {
                if self.awake(Domain::Gt) {
                    84 << 11
                } else {
                    0
                }
            }
            _ if !self.reachable(offset) => 0,
            _ if offset == BLITTER_BASE + RING_MI_MODE => {
                let mode = self.raw(offset);
                if mode & STOP_RING != 0 { mode | MODE_IDLE } else { mode }
            }
            _ if offset == BLITTER_BASE + RING_RESET_CTL => {
                let control = self.raw(offset);
                if control & RESET_REQUEST != 0 { control | RESET_READY } else { control }
            }
            _ => self.raw(offset),
        }
    }

    fn write(&mut self, offset: u32, value: u32) {
        if self.absent || !self.reachable(offset) {
            return;
        }
        let value = if MASKED.contains(&offset) {
            let mask = value >> 16;
            (self.raw(offset) & !mask) | (value & mask)
        } else {
            value
        };
        if offset == FORCEWAKE_GT || offset == FORCEWAKE_RENDER {
            let before = self.raw(offset);
            if value & FORCEWAKE_KERNEL != 0 && before & FORCEWAKE_KERNEL == 0 && self.forcewake_drops > 0 {
                self.forcewake_drops -= 1;
                self.withheld.insert(offset);
            }
            if value & FORCEWAKE_KERNEL_FALLBACK != 0 || value & FORCEWAKE_KERNEL == 0 {
                self.withheld.remove(&offset);
            }
        }
        if offset == GDRST {
            if value & GDRST_BLITTER != 0 {
                self.resets += 1;
                let engine: Vec<u32> = self.registers.range(BLITTER_BASE..BLITTER_BASE + 0x1000).map(|(&r, _)| r).collect();
                for register in engine {
                    self.registers.remove(&register);
                }
            }
            return;
        }
        if offset == BLITTER_BASE + RING_EIR {
            // Writing ones clears.
            let eir = self.raw(offset);
            self.registers.insert(offset, eir & !value);
            return;
        }
        self.registers.insert(offset, value);
        if offset == BLITTER_BASE + RING_EXECLIST_CONTROL && value & EXECLIST_LOAD != 0 {
            self.submit();
        }
    }

    fn read_ggtt(&mut self, index: u32) -> u64 {
        self.ggtt.get(&index).copied().unwrap_or(0)
    }

    fn write_ggtt(&mut self, index: u32, entry: u64) {
        self.ggtt.insert(index, entry);
    }

    fn micros(&mut self) -> u64 {
        self.time += 7;
        self.time
    }

    fn allocate(&mut self, pages: usize) -> Option<u64> {
        let start = self.next_page;
        self.next_page += pages as u64 * ggtt::PAGE;
        Some(start)
    }

    fn free(&mut self, _: u64, pages: usize) {
        self.freed += pages as u32;
    }

    fn read_memory(&mut self, address: u64) -> u32 {
        if let Some(&value) = self.cache.get(&address) {
            if value == 0xBAD0_CAC3 {
                self.cache_errors.push(format!("the processor read an old copy of {address:#x}"));
            }
            return value;
        }
        let value = self.memory.get(&address).copied().unwrap_or(0);
        self.cache.insert(address, value);
        value
    }

    fn write_memory(&mut self, address: u64, value: u32) {
        self.cache.insert(address, value);
        self.dirty.insert(address / 64);
    }

    fn flush(&mut self, address: u64, bytes: usize) {
        let lines: Vec<u64> = self.cache.range(address..address + bytes as u64).map(|(&a, _)| a).collect();
        for at in lines {
            let value = self.cache.remove(&at).unwrap();
            if self.dirty.contains(&(at / 64)) {
                self.memory.insert(at, value);
            }
        }
        let first = address / 64;
        for line in first..(address + bytes as u64).div_ceil(64) {
            self.dirty.remove(&line);
        }
    }
}
