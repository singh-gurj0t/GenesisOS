//! A logical ring context: what an engine loads when execlists give it a
//! context, and saves back when it's done. Its first page is the context's
//! own status page (the PPHWSP); its registers follow, as a list of
//! MI_LOAD_REGISTER_IMM commands with (register, value) pairs, laid out as
//! the engine itself would save them. A new context gives only the first
//! few, and is marked so the engine loads nothing else (restore inhibit).
//! The layout for Gen12's copy engines is i915's `gen12_xcs_offsets`
//! (`gt/intel_lrc.c`); the values it fills in are `__lrc_init_regs`'s.

use alloc::vec;
use alloc::vec::Vec;

use crate::commands::{MI_BATCH_BUFFER_END, load_register_immediate};
use crate::regs::masked_enable;

/// Pages: the context's status page, two of registers (as i915 gives a
/// copy engine), and two more as i915 keeps on Gen12 for its own batches.
pub const PAGES: usize = 5;
/// The registers start one page in.
pub const STATE_PAGE: usize = 1;

// Where values are in the register state, in dwords (i915's CTX_* in
// `gt/intel_lrc_reg.h`; each is a register's offset's dword plus one).
pub const CONTEXT_CONTROL: usize = 0x02 + 1;
pub const RING_HEAD: usize = 0x04 + 1;
pub const RING_TAIL: usize = 0x06 + 1;
pub const RING_START: usize = 0x08 + 1;
pub const RING_CTL: usize = 0x0A + 1;
pub const BB_STATE: usize = 0x10 + 1;
pub const TIMESTAMP: usize = 0x22 + 1;
pub const PDP0_HIGH: usize = 0x30 + 1;
pub const PDP0_LOW: usize = 0x32 + 1;

/// RING_CONTEXT_CONTROL's bits.
const RESTORE_INHIBIT: u32 = 1 << 0;
const INHIBIT_SYN_CTX_SWITCH: u32 = 1 << 3;

/// A Gen12 copy engine's saved registers, from its base: how many dwords
/// to skip, then which registers one MI_LOAD_REGISTER_IMM loads.
const COPY_ENGINE_LAYOUT: [(usize, &[u32]); 2] = [
    (1, &[0x244, 0x034, 0x030, 0x038, 0x03C, 0x168, 0x140, 0x110, 0x1C0, 0x1C4, 0x1C8, 0x180, 0x2B4]),
    (5, &[0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270]),
];

/// The ring a context runs: where it is (a GGTT address), how big (a
/// multiple of 4 KiB), and where the engine starts and stops in it.
#[derive(Clone, Copy, Debug)]
pub struct Ring {
    pub start: u32,
    pub size: u32,
    pub head: u32,
    pub tail: u32,
}

/// The register state (a page of dwords) for a copy engine whose registers
/// start at `base`, running `ring`, with page tables at physical `pml4`, to
/// be loaded for the first time.
pub fn copy_engine_state(base: u32, ring: Ring, pml4: u64) -> Vec<u32> {
    let mut state = vec![0u32; 1024];
    let mut at = 0;
    for (skip, registers) in COPY_ENGINE_LAYOUT {
        at += skip;
        state[at] = load_register_immediate(registers.len() as u32);
        at += 1;
        for &register in registers {
            state[at] = base + register;
            at += 2;
        }
    }
    // The end of what's loaded.
    state[at] = MI_BATCH_BUFFER_END | 1;
    // Load nothing but these, and don't switch contexts in the middle of
    // a command.
    state[CONTEXT_CONTROL] = masked_enable(INHIBIT_SYN_CTX_SWITCH) | RESTORE_INHIBIT << 16 | RESTORE_INHIBIT;
    state[RING_START] = ring.start;
    state[RING_HEAD] = ring.head;
    state[RING_TAIL] = ring.tail;
    state[RING_CTL] = (ring.size - 4096) | crate::regs::RING_VALID;
    state[PDP0_HIGH] = (pml4 >> 32) as u32;
    state[PDP0_LOW] = pml4 as u32;
    state
}

// The descriptor an engine is given: the context's GGTT address and how it
// works in the low half, which context it is in the high half (i915's
// `lrc_descriptor`, and the IDs of `__execlists_schedule_in`).

const VALID: u64 = 1 << 0;
const FORCE_RESTORE: u64 = 1 << 2;
/// Addresses in 4-level page tables (INTEL_LEGACY_64B_CONTEXT).
const ADDRESSING_64_BIT: u64 = 3 << 3;
const PRIVILEGED: u64 = 1 << 8;
const SW_CONTEXT_ID_SHIFT: u32 = 37;
const ENGINE_INSTANCE_SHIFT: u32 = 48;
const ENGINE_CLASS_SHIFT: u32 = 61;

/// The descriptor for the context at GGTT address `ggtt`, with software ID
/// `id` (1 to 2046), on engine `class` / `instance`, loaded afresh.
pub fn descriptor(ggtt: u32, id: u32, class: u32, instance: u32) -> u64 {
    (ggtt as u64 & !0xFFF)
        | ADDRESSING_64_BIT
        | VALID
        | PRIVILEGED
        | FORCE_RESTORE
        | (id as u64) << SW_CONTEXT_ID_SHIFT
        | (instance as u64) << ENGINE_INSTANCE_SHIFT
        | (class as u64) << ENGINE_CLASS_SHIFT
}

/// What one context status buffer entry says (Gen12's layout, as i915's
/// `intel_execlists_submission.c` describes it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// The software ID of the context the engine switched to, if any.
    pub to: Option<u32>,
    /// The one it switched away from, if any.
    pub away: Option<u32>,
    /// It switched to a newly submitted queue.
    pub new_queue: bool,
    /// Why it switched away: 0 when the context finished its ring.
    pub detail: u32,
}

const IDLE_ID: u32 = 0x7FF;

impl Status {
    pub fn decode(low: u32, high: u32) -> Status {
        let id = |dword: u32| Some((dword >> 15) & 0x7FF).filter(|&id| id != IDLE_ID);
        Status { to: id(low), away: id(high), new_queue: low & 1 != 0, detail: high & 0xF }
    }

    pub fn text(&self) -> alloc::string::String {
        let context = |id: Option<u32>| id.map_or(alloc::string::String::from("idle"), |id| alloc::format!("context {id}"));
        let why = match (self.away, self.detail) {
            (None, _) => "",
            (Some(_), 0) => " (it finished its ring)",
            (Some(_), 5) => " (it was preempted)",
            (Some(_), _) => " (it waits)",
        };
        alloc::format!("{} to {}{why}", context(self.away), context(self.to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_i915s_offsets() {
        let ring = Ring { start: 0x2000_6000, size: 4096, head: 0, tail: 72 };
        let state = copy_engine_state(0x22000, ring, 0x1_2345_6000);
        // Each value sits after its register, where i915's CTX_* say.
        let at = |index: usize, register: u32| assert_eq!(state[index - 1], 0x22000 + register, "dword {index}");
        at(CONTEXT_CONTROL, 0x244);
        at(RING_HEAD, 0x034);
        at(RING_TAIL, 0x030);
        at(RING_START, 0x038);
        at(RING_CTL, 0x03C);
        at(BB_STATE, 0x110);
        at(TIMESTAMP, 0x3A8);
        at(0x24 + 1, 0x28C); // PDP3's high half
        at(PDP0_HIGH, 0x274);
        at(PDP0_LOW, 0x270);
        // MI_LOAD_REGISTER_IMM of 13 and 9 registers, posted, with
        // addresses relative to the engine (Gen11 on).
        assert_eq!(state[1], 0x1108_1019);
        assert_eq!(state[33], 0x1108_1011);
        assert_eq!(state[52], 0x0500_0001);
        assert_eq!(state[CONTEXT_CONTROL], 0x0009_0009);
        assert_eq!(state[RING_CTL], 1);
        assert_eq!((state[PDP0_HIGH], state[PDP0_LOW]), (1, 0x2345_6000));
        assert_eq!((state[RING_START], state[RING_TAIL]), (0x2000_6000, 72));
    }

    #[test]
    fn descriptors() {
        let d = descriptor(0x2000_1000, 1, 3, 0);
        assert_eq!(d as u32, 0x2000_111D);
        assert_eq!((d >> 32) as u32, 0x6000_0020);
    }

    #[test]
    fn status_entries() {
        // Switched to context 1 from idle, then context 1 finished.
        let start = Status::decode(1 | 1 << 15, IDLE_ID << 15);
        assert_eq!(start, Status { to: Some(1), away: None, new_queue: true, detail: 0 });
        let done = Status::decode(IDLE_ID << 15, 1 << 15);
        assert_eq!(done, Status { to: None, away: Some(1), new_queue: false, detail: 0 });
        assert_eq!(done.text(), "context 1 to idle (it finished its ring)");
    }
}
