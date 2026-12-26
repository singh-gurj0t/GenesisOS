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
configuration; `gpu flip` and `gpu screen on` also set its interrupts by
message (MSI) up there, and put that back.

Of the display's registers there's one that changes the screen, where the
picture it shows is (`PLANE_SURF`), and a few that say which of its events
interrupt the processor. Its power, clocks, PLLs, links, resolution and
the panel's own power are never written, by any command.
The chip's clocks and speeds stay the firmware's too.

Of its power management there's its sleep between jobs (RC6), which only
`gpu sleep on` turns on. It says what the firmware had in each of these
registers, and `gpu sleep off` puts that back. While it's on, and only
then, the other commands write two of them too (`GEN6_RC_CONTROL` and
`GEN6_RC_STATE`), to say when there's work and when there's none.

`gpu` writes three registers besides those that wake the chip: the mailbox
of the processor's power controller, to ask it two things that i915 asks at
each start (how long memory takes to answer at each of its sleep levels,
and how long it's away while it changes its speed). It only answers; nothing
is changed by it. If the mailbox is in use, it's left alone.

| Register | i915's name | What for | `gpu` | `gpu blit` | `gpu render` | `gpu flip`, `gpu screen on` | `gpu sleep on`, `gpu sleep off` |
|---|---|---|---|---|---|---|---|
| `0xa188` | `FORCEWAKE_GT_GEN9` | keeps the GT awake, then lets it sleep | yes | yes | yes | yes | yes |
| `0xa278` | `FORCEWAKE_RENDER_GEN9` | the same for the render domain | yes | yes | yes | yes | yes |
| `0xa540` | `FORCEWAKE_MEDIA_VDBOX_GEN11(0)` | the same for video decode engine 0 | | | | | yes |
| `0xa548` | `FORCEWAKE_MEDIA_VDBOX_GEN11(2)` | the same for video decode engine 2 | | | | | yes |
| `0xa560` | `FORCEWAKE_MEDIA_VEBOX_GEN11(0)` | the same for the video enhancement engine | | | | | yes |
| `0x138124` | `GEN6_PCODE_MAILBOX` | asks the processor's power controller how long memory takes to answer | yes | | | | |
| `0x138128` | `GEN6_PCODE_DATA0` | the same: for which levels | yes | | | | |
| `0x13812c` | `GEN6_PCODE_DATA1` | the same: always 0 | yes | | | | |
| `0xa090` | `GEN6_RC_CONTROL` | whether the GT sleeps when idle, and by its timers or at once (before and after work, if `gpu sleep on` was typed) | | yes | yes | yes | yes |
| `0xa094` | `GEN6_RC_STATE` | tells it to sleep (after work, if `gpu sleep on` was typed) | | yes | yes | yes | yes |
| `0xa09c` | `GEN6_RC6_WAKE_RATE_LIMIT` | when its timers find it idle enough | | | | | yes |
| `0xa0a0` | `GEN10_MEDIA_WAKE_RATE_LIMIT` | the same | | | | | yes |
| `0xa0a8` | `GEN6_RC_EVALUATION_INTERVAL` | the same | | | | | yes |
| `0xa0ac` | `GEN6_RC_IDLE_HYSTERSIS` | the same | | | | | yes |
| `0xa0b0` | `GEN6_RC_SLEEP` | the same | | | | | yes |
| `0xa0b8` | `GEN6_RC6_THRESHOLD` | the same | | | | | yes |
| `0xc3e4` | `GUC_MAX_IDLE_COUNT` | how long its small processor is idle before it says so | | | | | yes |
| `0x2054` | `RING_MAX_IDLE(RENDER_RING_BASE)` | the same for the render engine | | | | | yes |
| `0x22054` | `RING_MAX_IDLE(BLT_RING_BASE)` | the same for the blitter | | | | | yes |
| `0x1c0054` | `RING_MAX_IDLE(GEN11_BSD_RING_BASE)` | the same for video decode engine 0 | | | | | yes |
| `0x1d0054` | `RING_MAX_IDLE(GEN11_BSD3_RING_BASE)` | the same for video decode engine 2 | | | | | yes |
| `0x1c8054` | `RING_MAX_IDLE(GEN11_VEBOX_RING_BASE)` | the same for the video enhancement engine | | | | | yes |
| `0xa0c4` | `GEN9_MEDIA_PG_IDLE_HYSTERESIS` | how long the media part is idle before it loses its power | | | | | yes |
| `0xa0c8` | `GEN9_RENDER_PG_IDLE_HYSTERESIS` | the same for the render part | | | | | yes |
| `0xa210` | `GEN9_PG_ENABLE` | which parts may lose their power alone | | | | | yes |
| `0x4800` and the next 7 | `GEN12_PAT_INDEX` | what the eight cache settings of page tables mean | | yes | yes | yes | |
| `0x4000` and the next 63 | `GEN12_GLOBAL_MOCS` | what the cache settings of commands mean | | | yes | yes | |
| `0xb020` and the next 31 | `GEN9_LNCFCMOCS` | the same for the L3 cache | | | yes | yes | |
| `0xfdc` | `GEN8_MCR_SELECTOR` | which of several like units registers are read from | | | yes | yes | |
| `0x9550` | `GEN10_DFR_RATIO_EN_AND_CHICKEN` | a workaround | | | yes | yes | |
| `0x9424` | `GEN7_MISCCPCTL` | a workaround | | | yes | yes | |
| `0x941c` | `GEN6_GDRST` | resets the blitter or the render engine, never the whole chip | | yes | yes | yes | |
| `0xcec4` | `GEN12_RING_FAULT_REG` | forgets a page fault once it's been read | | | yes | yes | |
| `0xcee4` | `GEN12_BLT_TLB_INV_CR` | has the blitter forget page tables | | | yes | yes | |
| `0xceec` | `GEN12_OA_TLB_INV_CR` | the same for the performance counters | | | yes | yes | |
| `0x4248` | `GEN12_BCS0_AUX_INV` | the same for the blitter's compression tables | | | yes | yes | |
| `0x22080` | `RING_HWS_PGA` | the blitter: where its status page is | | yes | yes | yes | |
| `0x22098` | `RING_HWSTAM` | the blitter: no interrupts written there | | yes | yes | yes | |
| `0x2209c` | `RING_MI_MODE` | the blitter: stop, or go | | yes | yes | yes | |
| `0x220b0` | `RING_EIR` | the blitter: forgets old errors | | yes | yes | yes | |
| `0x220b4` | `RING_EMR` | the blitter: which errors it tells of | | yes | yes | yes | |
| `0x220d0` | `RING_RESET_CTL` | the blitter: ready for a reset | | yes | yes | yes | |
| `0x2229c` | `RING_MODE_GEN7` | the blitter: takes execlists | | yes | yes | yes | |
| `0x223a0` | `RING_CONTEXT_STATUS_PTR` | the blitter: where its reports start | | yes | yes | yes | |
| `0x22510` and the next 3 | `RING_EXECLIST_SQ_CONTENTS` | the blitter: the context to run | | yes | yes | yes | |
| `0x22550` | `RING_EXECLIST_CONTROL` | the blitter: runs it | | yes | yes | yes | |
| `0x220c4` | `RING_CMD_CCTL` | the blitter: cache settings of its own accesses | | | yes | yes | |
| `0x22204` | `BLIT_CCTL` | the blitter: cache settings of blits | | | yes | yes | |
| `0x224d0` and the next 11 | `RING_FORCE_TO_NONPRIV` | the blitter: registers programs may use | | | yes | yes | |
| `0xced8` | `GEN12_GFX_TLB_INV_CR` | has the render engine forget page tables | | | yes | | |
| `0x4208` | `GEN12_CCS_AUX_INV` | the same for its compression tables | | | yes | | |
| `0x2080` | `RING_HWS_PGA` | the render engine: as the blitter's | | | yes | | |
| `0x2098` | `RING_HWSTAM` | the render engine: as the blitter's | | | yes | | |
| `0x209c` | `RING_MI_MODE` | the render engine: as the blitter's | | | yes | | |
| `0x20b0` | `RING_EIR` | the render engine: as the blitter's | | | yes | | |
| `0x20b4` | `RING_EMR` | the render engine: as the blitter's | | | yes | | |
| `0x20d0` | `RING_RESET_CTL` | the render engine: as the blitter's | | | yes | | |
| `0x229c` | `RING_MODE_GEN7` | the render engine: as the blitter's | | | yes | | |
| `0x23a0` | `RING_CONTEXT_STATUS_PTR` | the render engine: as the blitter's | | | yes | | |
| `0x2510` and the next 3 | `RING_EXECLIST_SQ_CONTENTS` | the render engine: as the blitter's | | | yes | | |
| `0x2550` | `RING_EXECLIST_CONTROL` | the render engine: as the blitter's | | | yes | | |
| `0x20c4` | `RING_CMD_CCTL` | the render engine: as the blitter's | | | yes | | |
| `0x24d0` and the next 11 | `RING_FORCE_TO_NONPRIV` | the render engine: as the blitter's | | | yes | | |
| `0x2050` | `RING_PSMI_CTL` | a workaround | | | yes | | |
| `0xb004` | `GEN8_GARBCNTL` | a setting | | | yes | | |
| `0x20a0` | `GEN7_FF_THREAD_MODE` | a workaround | | | yes | | |
| `0x20ec` | `GEN9_CS_DEBUG_MODE1` | a workaround | | | yes | | |
| `0x20d8` | `GEN12_CS_DEBUG_MODE2` | forgets cached instructions and states | | | yes | | |
| `0x20e0` | `GEN7_FF_SLICE_CS_CHICKEN1` | lets a context say how it may be interrupted | | | yes | | |
| `0x2580` | `GEN8_CS_CHICKEN1` | how it may be | | | yes | | |
| `0xe4f4` | `GEN8_ROW_CHICKEN2` | a workaround | | | yes | | |
| `0xe48c` | `GEN9_ROW_CHICKEN4` | a workaround | | | yes | | |
| `0xe18c` | `GEN10_SAMPLER_MODE` | a workaround | | | yes | | |
| `0x7018` | `HIZ_CHICKEN` | a workaround | | | yes | | |
| `0x7300` | `COMMON_SLICE_CHICKEN4` | a workaround | | | yes | | |
| `0x7304` | `GEN11_COMMON_SLICE_CHICKEN3` | a workaround | | | yes | | |
| `0x6604` | `GEN12_FF_MODE2` | a workaround | | | yes | | |
| `0x5584` | `GEN8_WM_CHICKEN2` | a workaround | | | yes | | |
| `0x7019c` | `PLANE_SURF(PIPE_A, PLANE_1)` | which picture is shown | | | | yes | |
| `0x190010` | `GEN11_GFX_MSTR_IRQ` | all interrupts on or off | | | | yes | |
| `0x190018` | `GEN11_GT_INTR_DW(0)` | takes what engines interrupted for | | | | yes | |
| `0x190070` | `GEN11_IIR_REG_SELECTOR(0)` | asks an engine what it was | | | | yes | |
| `0x190060` | `GEN11_INTR_IDENTITY_REG(0)` | takes the answer | | | | yes | |
| `0x190030` | `GEN11_RENDER_COPY_INTR_ENABLE` | which the engines send | | | | yes | |
| `0x190090` | `GEN11_RCS0_RSVD_INTR_MASK` | the same, for the render engine | | | | yes | |
| `0x1900a0` | `GEN11_BCS_RSVD_INTR_MASK` | the same, for the blitter | | | | yes | |
| `0x44200` | `GEN11_DISPLAY_INT_CTL` | the display's on or off | | | | yes | |
| `0x44404` | `GEN8_DE_PIPE_IMR(PIPE_A)` | which of the display's are noted | | | | yes | |
| `0x44408` | `GEN8_DE_PIPE_IIR(PIPE_A)` | takes them | | | | yes | |
| `0x4440c` | `GEN8_DE_PIPE_IER(PIPE_A)` | which it sends | | | | yes | |
| `0x4444c` | `GEN8_DE_PORT_IER` | off meanwhile | | | | yes | |
| `0x4446c` | `GEN8_DE_MISC_IER` | off meanwhile | | | | yes | |
| `0x4447c` | `GEN11_DE_HPD_IER` | off meanwhile | | | | yes | |
| `0xc400c` | `SDEIER` | off meanwhile | | | | yes | |
| `0x444fc` | `GEN11_GU_MISC_IER` | off meanwhile | | | | yes | |
| `0x444ec` | `GEN8_PCU_IER` | off meanwhile | | | | yes | |
| `0x190034` | `GEN11_VCS_VECS_INTR_ENABLE` | off meanwhile | | | | yes | |
| `0x190038` | `GEN11_GUC_SG_INTR_ENABLE` | off meanwhile | | | | yes | |
| `0x19003c` | `GEN11_GPM_WGBOXPERF_INTR_ENABLE` | off meanwhile | | | | yes | |
| `0x190040` | `GEN11_CRYPTO_RSVD_INTR_ENABLE` | off meanwhile | | | | yes | |
