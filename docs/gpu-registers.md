# What Genesis writes on the graphics chip

Every register Genesis's driver for Intel graphics writes on a real chip,
and which of the terminal's commands writes it. The kernel refuses to
write any other (the command then says so), and this list is checked
against the driver's own ([`gpu/src/writes.rs`](../gpu/src/writes.rs)) and
against what each command writes on the simulated chip whenever
`cargo test -p genesis-gpu` runs. What the commands are for is in
[Graphics](architecture.md#graphics-the-gpu), and how to try them in
[Genesis on a real PC](real-hardware.md#trying-the-graphics-commands).

Nothing here is written at boot: only when a command is typed. None of it
outlasts a restart. The offsets are from the start of the chip's registers
(BAR0), and the names are those of Linux's i915 driver, where each was
looked up.

Besides these, the commands that give the engines work write entries of the
chip's global page table (GGTT) that nothing uses, above what the firmware
uses, and put them back (`gpu blit`'s stay till the restart). If the
firmware left the chip's bus mastering off, they turn it on in its PCI
configuration.

None of the display's registers are written, by any command.
The chip's power management (its clocks and speeds) stays the firmware's
too.

| Register | i915's name | What for | `gpu` | `gpu blit` | `gpu render` |
|---|---|---|---|---|---|
| `0xa188` | `FORCEWAKE_GT_GEN9` | keeps the GT awake, then lets it sleep | yes | yes | yes |
| `0xa278` | `FORCEWAKE_RENDER_GEN9` | the same for the render domain | yes | yes | yes |
| `0x4800` and the next 7 | `GEN12_PAT_INDEX` | what the eight cache settings of page tables mean | | yes | yes |
| `0x4000` and the next 63 | `GEN12_GLOBAL_MOCS` | what the cache settings of commands mean | | | yes |
| `0xb020` and the next 31 | `GEN9_LNCFCMOCS` | the same for the L3 cache | | | yes |
| `0xfdc` | `GEN8_MCR_SELECTOR` | which of several like units registers are read from | | | yes |
| `0x9550` | `GEN10_DFR_RATIO_EN_AND_CHICKEN` | a workaround | | | yes |
| `0x9424` | `GEN7_MISCCPCTL` | a workaround | | | yes |
| `0x941c` | `GEN6_GDRST` | resets the blitter or the render engine, never the whole chip | | yes | yes |
| `0xcec4` | `GEN12_RING_FAULT_REG` | forgets a page fault once it's been read | | | yes |
| `0xcee4` | `GEN12_BLT_TLB_INV_CR` | has the blitter forget page tables | | | yes |
| `0xceec` | `GEN12_OA_TLB_INV_CR` | the same for the performance counters | | | yes |
| `0x4248` | `GEN12_BCS0_AUX_INV` | the same for the blitter's compression tables | | | yes |
| `0x22080` | `RING_HWS_PGA` | the blitter: where its status page is | | yes | yes |
| `0x22098` | `RING_HWSTAM` | the blitter: no interrupts written there | | yes | yes |
| `0x2209c` | `RING_MI_MODE` | the blitter: stop, or go | | yes | yes |
| `0x220b0` | `RING_EIR` | the blitter: forgets old errors | | yes | yes |
| `0x220b4` | `RING_EMR` | the blitter: which errors it tells of | | yes | yes |
| `0x220d0` | `RING_RESET_CTL` | the blitter: ready for a reset | | yes | yes |
| `0x2229c` | `RING_MODE_GEN7` | the blitter: takes execlists | | yes | yes |
| `0x223a0` | `RING_CONTEXT_STATUS_PTR` | the blitter: where its reports start | | yes | yes |
| `0x22510` and the next 3 | `RING_EXECLIST_SQ_CONTENTS` | the blitter: the context to run | | yes | yes |
| `0x22550` | `RING_EXECLIST_CONTROL` | the blitter: runs it | | yes | yes |
| `0x220c4` | `RING_CMD_CCTL` | the blitter: cache settings of its own accesses | | | yes |
| `0x22204` | `BLIT_CCTL` | the blitter: cache settings of blits | | | yes |
| `0x224d0` and the next 11 | `RING_FORCE_TO_NONPRIV` | the blitter: registers programs may use | | | yes |
| `0xced8` | `GEN12_GFX_TLB_INV_CR` | has the render engine forget page tables | | | yes |
| `0x4208` | `GEN12_CCS_AUX_INV` | the same for its compression tables | | | yes |
| `0x2080` | `RING_HWS_PGA` | the render engine: as the blitter's | | | yes |
| `0x2098` | `RING_HWSTAM` | the render engine: as the blitter's | | | yes |
| `0x209c` | `RING_MI_MODE` | the render engine: as the blitter's | | | yes |
| `0x20b0` | `RING_EIR` | the render engine: as the blitter's | | | yes |
| `0x20b4` | `RING_EMR` | the render engine: as the blitter's | | | yes |
| `0x20d0` | `RING_RESET_CTL` | the render engine: as the blitter's | | | yes |
| `0x229c` | `RING_MODE_GEN7` | the render engine: as the blitter's | | | yes |
| `0x23a0` | `RING_CONTEXT_STATUS_PTR` | the render engine: as the blitter's | | | yes |
| `0x2510` and the next 3 | `RING_EXECLIST_SQ_CONTENTS` | the render engine: as the blitter's | | | yes |
| `0x2550` | `RING_EXECLIST_CONTROL` | the render engine: as the blitter's | | | yes |
| `0x20c4` | `RING_CMD_CCTL` | the render engine: as the blitter's | | | yes |
| `0x24d0` and the next 11 | `RING_FORCE_TO_NONPRIV` | the render engine: as the blitter's | | | yes |
| `0x2050` | `RING_PSMI_CTL` | a workaround | | | yes |
| `0xb004` | `GEN8_GARBCNTL` | a setting | | | yes |
| `0x20a0` | `GEN7_FF_THREAD_MODE` | a workaround | | | yes |
| `0x20ec` | `GEN9_CS_DEBUG_MODE1` | a workaround | | | yes |
| `0x20d8` | `GEN12_CS_DEBUG_MODE2` | forgets cached instructions and states | | | yes |
| `0x20e0` | `GEN7_FF_SLICE_CS_CHICKEN1` | lets a context say how it may be interrupted | | | yes |
| `0x2580` | `GEN8_CS_CHICKEN1` | how it may be | | | yes |
| `0xe4f4` | `GEN8_ROW_CHICKEN2` | a workaround | | | yes |
| `0xe48c` | `GEN9_ROW_CHICKEN4` | a workaround | | | yes |
| `0xe18c` | `GEN10_SAMPLER_MODE` | a workaround | | | yes |
| `0x7018` | `HIZ_CHICKEN` | a workaround | | | yes |
| `0x7300` | `COMMON_SLICE_CHICKEN4` | a workaround | | | yes |
| `0x7304` | `GEN11_COMMON_SLICE_CHICKEN3` | a workaround | | | yes |
| `0x6604` | `GEN12_FF_MODE2` | a workaround | | | yes |
| `0x5584` | `GEN8_WM_CHICKEN2` | a workaround | | | yes |
