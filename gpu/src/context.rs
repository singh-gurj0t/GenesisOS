//! A logical ring context: what an engine loads when execlists give it a
//! context, and saves back when it's done. Its first page is the context's
//! own status page (the PPHWSP); its registers follow, as a list of
//! MI_LOAD_REGISTER_IMM commands with (register, value) pairs, laid out as
//! the engine itself would save them. A new context gives only the first
//! few, and is marked so the engine loads nothing else (restore inhibit).
//! The layouts are i915's `gen12_xcs_offsets` for Gen12's copy engines and
//! `gen12_rcs_offsets` for its render engine (`gt/intel_lrc.c`); the values
//! filled in are `__lrc_init_regs`'s and `lrc_update_regs`'s.
//!
//! The render engine's context is bigger: after its registers come 12 pages
//! of 3D state, in the chip's own form. What a program's context starts
//! with there is what the engine saved of a first one that only had the
//! workarounds loaded, so that none starts with what another program left.

use alloc::vec;
use alloc::vec::Vec;

use crate::commands::{FORCE_POSTED, MI_BATCH_BUFFER_END, MI_NOOP, load_register_immediate};
use crate::regs::masked_enable;

/// Pages: the context's status page, two of registers (as i915 gives a
/// copy engine), and two more as i915 keeps on Gen12 for its own batches.
pub const PAGES: usize = 5;
/// The registers start one page in.
pub const STATE_PAGE: usize = 1;
/// The render engine's: its status page and 13 of registers and 3D state
/// (GEN11_LR_CONTEXT_RENDER_SIZE), which the engine loads and saves...
pub const RENDER_SAVED_PAGES: usize = 14;
/// ...and a copy engine's.
pub const COPY_SAVED_PAGES: usize = 2;

// Where values are in the register state, in dwords (i915's CTX_* in
// `gt/intel_lrc_reg.h`; each is a register's offset's dword plus one).
pub const CONTEXT_CONTROL: usize = 0x02 + 1;
pub const RING_HEAD: usize = 0x04 + 1;
pub const RING_TAIL: usize = 0x06 + 1;
pub const RING_START: usize = 0x08 + 1;
pub const RING_CTL: usize = 0x0A + 1;
pub const BB_STATE: usize = 0x10 + 1;
/// Two batches run each time the context is loaded: one after its other
/// registers, one in the middle of them, at a place given apart.
pub const BATCH_PER_CONTEXT: usize = 0x12 + 1;
pub const BATCH_INDIRECT: usize = 0x14 + 1;
pub const BATCH_INDIRECT_PLACE: usize = 0x16 + 1;
pub const TIMESTAMP: usize = 0x22 + 1;
pub const PDP0_HIGH: usize = 0x30 + 1;
pub const PDP0_LOW: usize = 0x32 + 1;
/// (The render engine's only.)
pub const POWER_STATE: usize = 0x42 + 1;
pub const MI_MODE: usize = 0x60 + 1;
pub const BATCH_OFFSET: usize = 0x70 + 1;
pub const GPR0: usize = 0x74 + 1;
/// (The render engine's only.)
pub const COMMAND_BUFFER_CACHE: usize = 0xB6 + 1;

/// RING_CONTEXT_CONTROL's bits.
const RESTORE_INHIBIT: u32 = 1 << 0;
const INHIBIT_SYN_CTX_SWITCH: u32 = 1 << 3;

/// A Gen12 copy engine's saved registers, from its base: how many dwords
/// to skip, then which registers one MI_LOAD_REGISTER_IMM loads.
const COPY_ENGINE_LAYOUT: [(usize, &[u32]); 2] = [
    (1, &[0x244, 0x034, 0x030, 0x038, 0x03C, 0x168, 0x140, 0x110, 0x1C0, 0x1C4, 0x1C8, 0x180, 0x2B4]),
    (5, &[0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270]),
];

/// The render engine's: groups as above, each with whether its writes are
/// posted.
const RENDER_ENGINE_LAYOUT: [(usize, bool, &[u32]); 5] = [
    (1, true, &[0x244, 0x034, 0x030, 0x038, 0x03C, 0x168, 0x140, 0x110, 0x1C0, 0x1C4, 0x1C8, 0x180, 0x2B4]),
    (5, true, &[0x3A8, 0x28C, 0x288, 0x284, 0x280, 0x27C, 0x278, 0x274, 0x270]),
    (0, true, &[0x1B0, 0x5A8, 0x5AC]),
    (6, false, &[0x0C8]),
    (13, true, &{
        let mut registers = [0; 51];
        let first = [0x588, 0x588, 0x588, 0x588, 0x588, 0x588, 0x028, 0x09C, 0x0C0, 0x178, 0x17C, 0x358, 0x170, 0x150, 0x154, 0x158, 0x41C];
        let mut n = 0;
        while n < first.len() {
            registers[n] = first[n];
            n += 1;
        }
        // The 16 general registers, both halves of each.
        while n < 49 {
            registers[n] = 0x600 + (n - first.len()) as u32 * 4;
            n += 1;
        }
        registers[49] = 0x068;
        registers[50] = 0x084;
        registers
    }),
];

/// What a context is given besides its ring.
#[derive(Clone, Copy, Debug)]
pub struct Given {
    pub ring: Ring,
    /// The top page table's physical address.
    pub pml4: u64,
    /// Where (GGTT) the batches run as it's loaded are: the indirect one,
    /// and how many bytes it has (a multiple of 64), and the other.
    pub indirect: (u32, u32),
    pub per_context: u32,
    /// How many of the render engine's slices it has powered; 0 for a copy
    /// engine.
    pub slices: u32,
}

/// Fills in the first page of an engine's registers in `state`: all of it,
/// for a context that loads nothing but these (`first`), or what's the
/// context's own, over what the engine saved of another. `base`: where the
/// engine's registers start.
pub fn fill_in(state: &mut [u32], base: u32, given: &Given, first: bool) {
    let render = given.slices != 0;
    if first {
        state.fill(0);
    }
    let mut at = 0;
    let mut group = |skip: usize, posted: bool, registers: &[u32]| {
        at += skip;
        state[at] = load_register_immediate(registers.len() as u32) & !(!posted as u32 * FORCE_POSTED);
        at += 1;
        for &register in registers {
            state[at] = base + register;
            at += 2;
        }
        at
    };
    let mut end = 0;
    if render {
        for (skip, posted, registers) in RENDER_ENGINE_LAYOUT {
            end = group(skip, posted, registers);
        }
        // (One more dword the engine skips.)
        end += 1;
    } else {
        for (skip, registers) in COPY_ENGINE_LAYOUT {
            end = group(skip, true, registers);
        }
    }
    if first {
        state[end] = MI_BATCH_BUFFER_END | 1;
    }
    state[CONTEXT_CONTROL] = masked_enable(INHIBIT_SYN_CTX_SWITCH) | RESTORE_INHIBIT << 16 | if first { RESTORE_INHIBIT } else { 0 };
    state[TIMESTAMP] = 0;
    state[BATCH_OFFSET] = 0;
    // Not stopped.
    state[MI_MODE] = state[MI_MODE] & !crate::regs::STOP_RING | crate::regs::STOP_RING << 16;
    state[PDP0_HIGH] = (given.pml4 >> 32) as u32;
    state[PDP0_LOW] = given.pml4 as u32;
    set_ring(state, given.ring);
    if render {
        state[POWER_STATE] = crate::regs::POWER_STATE_ENABLE | given.slices << crate::regs::POWER_STATE_SLICES_SHIFT;
    }
    const VALID: u32 = 1 << 0;
    const FORCED: u32 = 1 << 2;
    /// GEN12_CTX_RCS_INDIRECT_CTX_OFFSET_DEFAULT.
    const PLACE: u32 = 0xD;
    let (indirect, bytes) = given.indirect;
    debug_assert!(indirect % 4096 == 0 && bytes > 0 && bytes % 64 == 0);
    state[BATCH_INDIRECT] = indirect | bytes / 64;
    state[BATCH_INDIRECT_PLACE] = PLACE << 6;
    state[BATCH_PER_CONTEXT] = given.per_context | FORCED | VALID;
}

/// Gives a context saved by the engine `ring` to run next.
pub fn set_ring(state: &mut [u32], ring: Ring) {
    state[RING_START] = ring.start;
    state[RING_HEAD] = ring.head;
    state[RING_TAIL] = ring.tail;
    state[RING_CTL] = (ring.size - 4096) | crate::regs::RING_VALID;
}

/// The indirect batch, which works round registers that don't come back
/// right by themselves as a context is loaded (`gen12_emit_indirect_ctx_rcs`
/// and `_xcs`). `state`: the GGTT address of the context's registers;
/// `aux`: the engine's register that drops its compression tables.
pub fn indirect_batch(state: u32, aux: u32, render: bool) -> Vec<u32> {
    use crate::commands::{copy_register, invalidate_aux, load_register_from, load_registers};
    use crate::regs::{CS_DEBUG_MODE2, INSTRUCTION_STATE_CACHE_INVALIDATE, RING_CMD_BUF_CCTL, RING_CONTEXT_TIMESTAMP, RING_GPR0};
    let saved = |index: usize| state + index as u32 * 4;
    let mut batch = Vec::new();
    batch.extend(load_register_from(RING_GPR0, saved(TIMESTAMP)));
    batch.extend(copy_register(RING_GPR0, RING_CONTEXT_TIMESTAMP));
    batch.extend(copy_register(RING_GPR0, RING_CONTEXT_TIMESTAMP));
    if render {
        batch.extend(load_register_from(RING_GPR0, saved(COMMAND_BUFFER_CACHE)));
        batch.extend(copy_register(RING_GPR0, RING_CMD_BUF_CCTL));
    }
    batch.extend(load_register_from(RING_GPR0, saved(GPR0)));
    batch.extend(invalidate_aux(aux));
    if render {
        // Wa_18022495364.
        batch.extend(load_registers(&[(CS_DEBUG_MODE2, masked_enable(INSTRUCTION_STATE_CACHE_INVALIDATE))]));
    }
    // Whole cache lines.
    batch.resize(batch.len().next_multiple_of(16), MI_NOOP);
    batch
}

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

pub const IDLE_ID: u32 = 0x7FF;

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
    fn render_layout_matches_i915s_offsets() {
        let ring = Ring { start: 0x2000_6000, size: 4096, head: 8, tail: 72 };
        let given = Given { ring, pml4: 0x1_2345_6000, indirect: (0x2001_0000, 128), per_context: 0x2001_1000, slices: 1 };
        let mut state = vec![7u32; 1024];
        fill_in(&mut state, 0x2000, &given, true);
        let at = |index: usize, register: u32| assert_eq!(state[index - 1], 0x2000 + register, "dword {index}");
        at(CONTEXT_CONTROL, 0x244);
        at(BATCH_PER_CONTEXT, 0x1C0);
        at(BATCH_INDIRECT, 0x1C4);
        at(BATCH_INDIRECT_PLACE, 0x1C8);
        at(TIMESTAMP, 0x3A8);
        at(PDP0_LOW, 0x270);
        // Where i915's CTX_R_PWR_CLK_STATE, lrc_ring_mi_mode, _gpr0 and
        // _cmd_buf_cctl say these are.
        at(POWER_STATE, 0x0C8);
        at(MI_MODE, 0x09C);
        at(BATCH_OFFSET, 0x158);
        at(GPR0, 0x600);
        at(COMMAND_BUFFER_CACHE, 0x084);
        // Its five MI_LOAD_REGISTER_IMMs, then the end.
        for (index, count, posted) in [(0x01, 13, true), (0x21, 9, true), (0x34, 3, true), (0x41, 1, false), (0x51, 51, true)] {
            assert_eq!(state[index], 0x1108_0000 | (posted as u32) << 12 | (2 * count - 1), "dword {index:#x}");
        }
        assert_eq!(state[0xB9], 0x0500_0001);
        assert_eq!(state[POWER_STATE], 0x8004_1000);
        assert_eq!(state[CONTEXT_CONTROL], 0x0009_0009);
        assert_eq!(state[MI_MODE], 0x0100_0000);
        assert_eq!((state[BATCH_INDIRECT], state[BATCH_INDIRECT_PLACE], state[BATCH_PER_CONTEXT]), (0x2001_0002, 0x340, 0x2001_1005));
        // Over a saved one, the rest stays, and it's all loaded.
        let mut saved = vec![7u32; 1024];
        fill_in(&mut saved, 0x2000, &given, false);
        assert_eq!((saved[0xB9], saved[1023], saved[CONTEXT_CONTROL]), (7, 7, 0x0009_0008));
        // Whole cache lines, for either engine.
        assert_eq!(indirect_batch(0x2000_1000, 0x4208, true).len(), 32);
        assert_eq!(indirect_batch(0x2000_1000, 0x4248, false).len(), 32);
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
