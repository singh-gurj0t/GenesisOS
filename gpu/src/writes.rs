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
    /// `gpu flip` and `gpu screen on`: the blitter, and page flips.
    Screen,
    /// `gpu sleep on` and `gpu sleep off`: the GT's sleep between jobs.
    Sleep,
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

const ALL: &[Command] = &[Read, Blit, Engines, Screen, Sleep];
const READ: &[Command] = &[Read];
const WORK: &[Command] = &[Blit, Engines, Screen];
const DRIVER: &[Command] = &[Engines, Screen];
const RENDER: &[Command] = &[Engines];
const SCREEN: &[Command] = &[Screen];
const SLEEP: &[Command] = &[Sleep];
const WORK_AND_SLEEP: &[Command] = &[Blit, Engines, Screen, Sleep];

pub const WRITES: &[Write] = &[
    // Awake or not.
    write(FORCEWAKE_GT, 1, "FORCEWAKE_GT_GEN9", "keeps the GT awake, then lets it sleep", ALL),
    write(FORCEWAKE_RENDER, 1, "FORCEWAKE_RENDER_GEN9", "the same for the render domain", ALL),
    write(forcewake_video(0), 1, "FORCEWAKE_MEDIA_VDBOX_GEN11(0)", "the same for video decode engine 0", SLEEP),
    write(forcewake_video(2), 1, "FORCEWAKE_MEDIA_VDBOX_GEN11(2)", "the same for video decode engine 2", SLEEP),
    write(forcewake_video_enhance(0), 1, "FORCEWAKE_MEDIA_VEBOX_GEN11(0)", "the same for the video enhancement engine", SLEEP),
    // The processor's power controller, asked how long the memory takes to
    // answer.
    write(MAILBOX, 1, "GEN6_PCODE_MAILBOX", "asks the processor's power controller how long memory takes to answer", READ),
    write(MAILBOX_DATA_0, 1, "GEN6_PCODE_DATA0", "the same: for which levels", READ),
    write(MAILBOX_DATA_1, 1, "GEN6_PCODE_DATA1", "the same: always 0", READ),
    // The GT's sleep (RC6). The commands that give engines work write these
    // two only after `gpu sleep on`.
    write(RC_CONTROL, 1, "GEN6_RC_CONTROL", "whether the GT sleeps when idle, and by its timers or at once (before and after work, if `gpu sleep on` was typed)", WORK_AND_SLEEP),
    write(RC_STATE, 1, "GEN6_RC_STATE", "tells it to sleep (after work, if `gpu sleep on` was typed)", WORK_AND_SLEEP),
    write(RC6_WAKE_RATE_LIMIT, 1, "GEN6_RC6_WAKE_RATE_LIMIT", "when its timers find it idle enough", SLEEP),
    write(MEDIA_WAKE_RATE_LIMIT, 1, "GEN10_MEDIA_WAKE_RATE_LIMIT", "the same", SLEEP),
    write(RC_EVALUATION_INTERVAL, 1, "GEN6_RC_EVALUATION_INTERVAL", "the same", SLEEP),
    write(RC_IDLE_HYSTERESIS, 1, "GEN6_RC_IDLE_HYSTERSIS", "the same", SLEEP),
    write(RC_SLEEP, 1, "GEN6_RC_SLEEP", "the same", SLEEP),
    write(RC6_THRESHOLD, 1, "GEN6_RC6_THRESHOLD", "the same", SLEEP),
    write(GUC_MAX_IDLE_COUNT, 1, "GUC_MAX_IDLE_COUNT", "how long its small processor is idle before it says so", SLEEP),
    write(RENDER_BASE + RING_MAX_IDLE, 1, "RING_MAX_IDLE(RENDER_RING_BASE)", "the same for the render engine", SLEEP),
    write(BLITTER_BASE + RING_MAX_IDLE, 1, "RING_MAX_IDLE(BLT_RING_BASE)", "the same for the blitter", SLEEP),
    write(video_base(0) + RING_MAX_IDLE, 1, "RING_MAX_IDLE(GEN11_BSD_RING_BASE)", "the same for video decode engine 0", SLEEP),
    write(video_base(2) + RING_MAX_IDLE, 1, "RING_MAX_IDLE(GEN11_BSD3_RING_BASE)", "the same for video decode engine 2", SLEEP),
    write(video_enhance_base(0) + RING_MAX_IDLE, 1, "RING_MAX_IDLE(GEN11_VEBOX_RING_BASE)", "the same for the video enhancement engine", SLEEP),
    write(MEDIA_IDLE_HYSTERESIS, 1, "GEN9_MEDIA_PG_IDLE_HYSTERESIS", "how long the media part is idle before it loses its power", SLEEP),
    write(RENDER_IDLE_HYSTERESIS, 1, "GEN9_RENDER_PG_IDLE_HYSTERESIS", "the same for the render part", SLEEP),
    write(POWER_GATING, 1, "GEN9_PG_ENABLE", "which parts may lose their power alone", SLEEP),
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
    // The display's: where the picture it shows is, and nothing else of it.
    write(PLANE_A_SURFACE, 1, "PLANE_SURF(PIPE_A, PLANE_1)", "which picture is shown", SCREEN),
    // Interrupts, put back as they were at the end.
    write(INTERRUPTS, 1, "GEN11_GFX_MSTR_IRQ", "all interrupts on or off", SCREEN),
    write(ENGINES_INTERRUPTING, 1, "GEN11_GT_INTR_DW(0)", "takes what engines interrupted for", SCREEN),
    write(INTERRUPT_SELECTOR, 1, "GEN11_IIR_REG_SELECTOR(0)", "asks an engine what it was", SCREEN),
    write(INTERRUPT_IDENTITY, 1, "GEN11_INTR_IDENTITY_REG(0)", "takes the answer", SCREEN),
    write(ENGINE_INTERRUPTS, 1, "GEN11_RENDER_COPY_INTR_ENABLE", "which the engines send", SCREEN),
    write(RENDER_INTERRUPT_MASK, 1, "GEN11_RCS0_RSVD_INTR_MASK", "the same, for the render engine", SCREEN),
    write(BLITTER_INTERRUPT_MASK, 1, "GEN11_BCS_RSVD_INTR_MASK", "the same, for the blitter", SCREEN),
    write(DISPLAY_INTERRUPTS, 1, "GEN11_DISPLAY_INT_CTL", "the display's on or off", SCREEN),
    write(PIPE_A_MASK, 1, "GEN8_DE_PIPE_IMR(PIPE_A)", "which of the display's are noted", SCREEN),
    write(PIPE_A_HAPPENED, 1, "GEN8_DE_PIPE_IIR(PIPE_A)", "takes them", SCREEN),
    write(PIPE_A_INTERRUPTS, 1, "GEN8_DE_PIPE_IER(PIPE_A)", "which it sends", SCREEN),
    // Others', off meanwhile if the firmware left any on.
    write(OTHER_INTERRUPTS[0], 1, "GEN8_DE_PORT_IER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[1], 1, "GEN8_DE_MISC_IER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[2], 1, "GEN11_DE_HPD_IER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[3], 1, "SDEIER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[4], 1, "GEN11_GU_MISC_IER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[5], 1, "GEN8_PCU_IER", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[6], 1, "GEN11_VCS_VECS_INTR_ENABLE", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[7], 1, "GEN11_GUC_SG_INTR_ENABLE", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[8], 1, "GEN11_GPM_WGBOXPERF_INTR_ENABLE", "off meanwhile", SCREEN),
    write(OTHER_INTERRUPTS[9], 1, "GEN11_CRYPTO_RSVD_INTR_ENABLE", "off meanwhile", SCREEN),
];

/// Whether `command` may write `register`.
pub fn allowed(command: Command, register: u32) -> bool {
    register % 4 == 0 && WRITES.iter().any(|write| write.by.contains(&command) && (write.register..write.register + 4 * write.count).contains(&register))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{CachedRam, Sim};
    use crate::{Hardware, blit, engine, ggtt, ids, info, panel, screen, sleep};
    use alloc::collections::BTreeSet;
    use alloc::string::String;
    use alloc::vec::Vec;

    const ROOM: ggtt::Room = ggtt::Room { from: 512 << 20, size: 4 << 30 };

    /// All `command` writes: with everything as it should be, with nothing
    /// as the driver wants it, with work that never ends, and after `gpu
    /// sleep on`.
    fn wrote(command: Command) -> BTreeSet<u32> {
        let mut all = BTreeSet::new();
        for (unsettled, hang, sleeps) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true)] {
            let mut sim = Sim::new();
            if sleeps && command != Sleep {
                let platform = ids::lookup(sim.pci().device).unwrap();
                assert!(sleep::turn_on(&mut sim, &platform, &mut Vec::new()).is_some());
                sim.sleeps = true;
                sim.wrote.clear();
            }
            sim.set_screen(320, 100);
            if unsettled {
                for register in [MCR_SELECTOR, GARBCNTL, RING_FAULT].into_iter().chain(OTHER_INTERRUPTS) {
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
            Read => {
                let platform = ids::lookup(pci.device).unwrap();
                info::read(sim, &pci, &platform, None);
                panel::report(sim, &platform, &Err(String::new()));
            }
            Blit => drop(blit::run(sim, ROOM, None)),
            Engines => drop(engine::try_out(sim, ROOM, &mut Vec::new())),
            Screen => {
                let (screen, picture) = (sim.screen(), sim.allocate(40).unwrap());
                screen::try_out(sim, ROOM, &pci, &screen, picture, true, &mut Vec::new());
            }
            Sleep => {
                let on = sleep::turn_on(sim, &ids::lookup(pci.device).unwrap(), &mut Vec::new()).unwrap();
                assert!(on.turn_off(sim, &mut Vec::new()).is_none());
            }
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
