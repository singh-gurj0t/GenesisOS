//! Every register the driver writes on a real chip, by which of the
//! terminal's commands: the kernel refuses to write any other
//! ([`allowed`]), so a mistake elsewhere can't. The names are those of
//! Linux's i915, where each was looked up; docs/gpu-registers.md has the
//! same list. (Contexts hold registers of their own engine besides, which
//! that loads from memory: see [`context`].)
//!
//! [`context`]: crate::context

use crate::regs::*;

/// What the terminal's `gpu` commands do with the chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// `gpu`: reads what it is.
    Read,
    /// `gpu blit`: one fill by the blitter.
    Blit,
    /// `gpu render`: the render engine and the blitter, run and reset.
    Engines,
}

pub struct Write {
    pub register: u32,
    /// How many, one after the other.
    pub count: u32,
    pub name: &'static str,
    pub what: &'static str,
    pub by: &'static [Command],
}

const fn write(register: u32, count: u32, name: &'static str, what: &'static str, by: &'static [Command]) -> Write {
    Write { register, count, name, what, by }
}

use Command::*;

const ALL: &[Command] = &[Read, Blit, Engines];
const WORK: &[Command] = &[Blit, Engines];
const DRIVER: &[Command] = &[Engines];
const RENDER: &[Command] = &[Engines];

pub const WRITES: &[Write] = &[
    // Awake or not.
    write(FORCEWAKE_GT, 1, "FORCEWAKE_GT_GEN9", "keeps the GT awake, then lets it sleep", ALL),
    write(FORCEWAKE_RENDER, 1, "FORCEWAKE_RENDER_GEN9", "the same for the render domain", ALL),
    // The chip's settings.
    write(pat_index(0), 8, "GEN12_PAT_INDEX", "what the eight cache settings of page tables mean", WORK),
    write(global_mocs(0), 64, "GEN12_GLOBAL_MOCS", "what the cache settings of commands mean", DRIVER),
    write(l3_mocs(0), 32, "GEN9_LNCFCMOCS", "the same for the L3 cache", DRIVER),
    write(MCR_SELECTOR, 1, "GEN8_MCR_SELECTOR", "which of several like units registers are read from", DRIVER),
    write(DFR_RATIO_AND_CHICKEN, 1, "GEN10_DFR_RATIO_EN_AND_CHICKEN", "a workaround", DRIVER),
    write(MISCCPCTL, 1, "GEN7_MISCCPCTL", "a workaround", DRIVER),
    write(GDRST, 1, "GEN6_GDRST", "resets the blitter or the render engine, never the whole chip", WORK),
    write(RING_FAULT, 1, "GEN12_RING_FAULT_REG", "forgets a page fault once it's been read", DRIVER),
    write(BLITTER_TLB_INVALIDATE, 1, "GEN12_BLT_TLB_INV_CR", "has the blitter forget page tables", DRIVER),
    write(COUNTERS_TLB_INVALIDATE, 1, "GEN12_OA_TLB_INV_CR", "the same for the performance counters", DRIVER),
    write(BLITTER_AUX_INVALIDATE, 1, "GEN12_BCS0_AUX_INV", "the same for the blitter's compression tables", DRIVER),
    // The blitter.
    write(BLITTER_BASE + RING_HWS_PGA, 1, "RING_HWS_PGA", "the blitter: where its status page is", WORK),
    write(BLITTER_BASE + RING_HWSTAM, 1, "RING_HWSTAM", "the blitter: no interrupts written there", WORK),
    write(BLITTER_BASE + RING_MI_MODE, 1, "RING_MI_MODE", "the blitter: stop, or go", WORK),
    write(BLITTER_BASE + RING_EIR, 1, "RING_EIR", "the blitter: forgets old errors", WORK),
    write(BLITTER_BASE + RING_EMR, 1, "RING_EMR", "the blitter: which errors it tells of", WORK),
    write(BLITTER_BASE + RING_RESET_CTL, 1, "RING_RESET_CTL", "the blitter: ready for a reset", WORK),
    write(BLITTER_BASE + RING_MODE, 1, "RING_MODE_GEN7", "the blitter: takes execlists", WORK),
    write(BLITTER_BASE + RING_CSB_POINTERS, 1, "RING_CONTEXT_STATUS_PTR", "the blitter: where its reports start", WORK),
    write(BLITTER_BASE + RING_EXECLIST_SQ, 4, "RING_EXECLIST_SQ_CONTENTS", "the blitter: the context to run", WORK),
    write(BLITTER_BASE + RING_EXECLIST_CONTROL, 1, "RING_EXECLIST_CONTROL", "the blitter: runs it", WORK),
    write(BLITTER_BASE + RING_CMD_CCTL, 1, "RING_CMD_CCTL", "the blitter: cache settings of its own accesses", DRIVER),
    write(BLITTER_BASE + BLIT_CCTL, 1, "BLIT_CCTL", "the blitter: cache settings of blits", DRIVER),
    write(BLITTER_BASE + RING_FORCE_TO_NONPRIV, ALLOWED_SLOTS, "RING_FORCE_TO_NONPRIV", "the blitter: registers programs may use", DRIVER),
    // The render engine: the same, and its workarounds.
    write(RENDER_TLB_INVALIDATE, 1, "GEN12_GFX_TLB_INV_CR", "has the render engine forget page tables", RENDER),
    write(RENDER_AUX_INVALIDATE, 1, "GEN12_CCS_AUX_INV", "the same for its compression tables", RENDER),
    write(RENDER_BASE + RING_HWS_PGA, 1, "RING_HWS_PGA", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_HWSTAM, 1, "RING_HWSTAM", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_MI_MODE, 1, "RING_MI_MODE", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_EIR, 1, "RING_EIR", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_EMR, 1, "RING_EMR", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_RESET_CTL, 1, "RING_RESET_CTL", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_MODE, 1, "RING_MODE_GEN7", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_CSB_POINTERS, 1, "RING_CONTEXT_STATUS_PTR", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_EXECLIST_SQ, 4, "RING_EXECLIST_SQ_CONTENTS", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_EXECLIST_CONTROL, 1, "RING_EXECLIST_CONTROL", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_CMD_CCTL, 1, "RING_CMD_CCTL", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_FORCE_TO_NONPRIV, ALLOWED_SLOTS, "RING_FORCE_TO_NONPRIV", "the render engine: as the blitter's", RENDER),
    write(RENDER_BASE + RING_PSMI_CTL, 1, "RING_PSMI_CTL", "a workaround", RENDER),
    write(GARBCNTL, 1, "GEN8_GARBCNTL", "a setting", RENDER),
    write(FF_THREAD_MODE, 1, "GEN7_FF_THREAD_MODE", "a workaround", RENDER),
    write(CS_DEBUG_MODE1, 1, "GEN9_CS_DEBUG_MODE1", "a workaround", RENDER),
    write(CS_DEBUG_MODE2, 1, "GEN12_CS_DEBUG_MODE2", "forgets cached instructions and states", RENDER),
    write(FF_SLICE_CS_CHICKEN1, 1, "GEN7_FF_SLICE_CS_CHICKEN1", "lets a context say how it may be interrupted", RENDER),
    write(CS_CHICKEN1, 1, "GEN8_CS_CHICKEN1", "how it may be", RENDER),
    write(ROW_CHICKEN2, 1, "GEN8_ROW_CHICKEN2", "a workaround", RENDER),
    write(ROW_CHICKEN4, 1, "GEN9_ROW_CHICKEN4", "a workaround", RENDER),
    write(SAMPLER_MODE, 1, "GEN10_SAMPLER_MODE", "a workaround", RENDER),
    write(HIZ_CHICKEN, 1, "HIZ_CHICKEN", "a workaround", RENDER),
    write(COMMON_SLICE_CHICKEN4, 1, "COMMON_SLICE_CHICKEN4", "a workaround", RENDER),
    write(COMMON_SLICE_CHICKEN3, 1, "GEN11_COMMON_SLICE_CHICKEN3", "a workaround", RENDER),
    write(FF_MODE2, 1, "GEN12_FF_MODE2", "a workaround", RENDER),
    write(WM_CHICKEN2, 1, "GEN8_WM_CHICKEN2", "a workaround", RENDER),
];

/// Whether `command` may write `register`.
pub fn allowed(command: Command, register: u32) -> bool {
    register % 4 == 0 && WRITES.iter().any(|write| write.by.contains(&command) && (write.register..write.register + 4 * write.count).contains(&register))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{CachedRam, Sim};
    use crate::{blit, engine, ggtt, ids, info};
    use alloc::collections::BTreeSet;
    use alloc::vec::Vec;

    const ROOM: ggtt::Room = ggtt::Room { from: 512 << 20, size: 4 << 30 };

    /// All `command` writes: with everything as it should be, with nothing
    /// as the driver wants it, and with work that never ends.
    fn wrote(command: Command) -> BTreeSet<u32> {
        let mut all = BTreeSet::new();
        for (unsettled, hang) in [(false, false), (true, false), (false, true)] {
            let mut sim = Sim::new();
            if unsettled {
                for register in [MCR_SELECTOR, GARBCNTL, RING_FAULT] {
                    sim.change(register, u32::MAX);
                }
            }
            sim.hang = hang;
            run(command, &mut sim);
            all.append(&mut sim.wrote);
        }
        all
    }

    fn run(command: Command, sim: &mut Sim<CachedRam>) {
        let pci = sim.pci();
        match command {
            Read => drop(info::read(sim, &pci, &ids::lookup(pci.device).unwrap(), None)),
            Blit => drop(blit::run(sim, ROOM, None)),
            Engines => drop(engine::try_out(sim, ROOM, &mut Vec::new())),
        }
    }

    #[test]
    fn lists_what_each_command_writes() {
        for command in ALL.iter().copied() {
            let wrote = wrote(command);
            let listed: BTreeSet<u32> =
                WRITES.iter().filter(|write| write.by.contains(&command)).flat_map(|write| (0..write.count).map(|n| write.register + 4 * n)).collect();
            let hex = |registers: Vec<&u32>| registers.into_iter().map(|register| alloc::format!("{register:#x}")).collect::<Vec<_>>();
            assert!(wrote.is_subset(&listed), "{command:?} also writes {:?}", hex(wrote.difference(&listed).collect()));
            assert!(listed.is_subset(&wrote), "{command:?} never writes {:?}", hex(listed.difference(&wrote).collect()));
            assert!(wrote.iter().all(|&register| allowed(command, register)));
        }
        assert!(!allowed(Read, GDRST) && !allowed(Engines, GDRST + 1) && !allowed(Engines, PLANE_A_SURFACE));
    }

    /// The list, as docs/gpu-registers.md has it.
    fn table() -> alloc::string::String {
        let mut table = alloc::string::String::new();
        for write in WRITES {
            let mut row = alloc::format!("| `{:#x}`", write.register);
            if write.count > 1 {
                row += &alloc::format!(" and the next {}", write.count - 1);
            }
            row += &alloc::format!(" | `{}` | {} |", write.name, write.what);
            for command in ALL {
                row += if write.by.contains(command) { " yes |" } else { " |" };
            }
            table += &row;
            table.push('\n');
        }
        table
    }

    #[test]
    fn the_docs_have_the_same_list() {
        let docs = include_str!("../../docs/gpu-registers.md");
        assert!(docs.contains(&table()), "docs/gpu-registers.md should have:\n{}", table());
    }
}
