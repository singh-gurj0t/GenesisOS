//! The registers the driver uses, as i915 names them (mostly
//! `gt/intel_gt_regs.h` and `gt/intel_engine_regs.h`): offsets in BAR0,
//! and in the PCI configuration space.

// PCI configuration space.

/// GMCH_CTRL (16 bits): how big the GGTT's entries and stolen memory are.
pub const PCI_GMCH_CONTROL: u8 = 0x50;
/// BDSM (Gen11 on, 64 bits over two dwords): where stolen memory starts.
pub const PCI_BDSM_LOW: u8 = 0xC0;
pub const PCI_BDSM_HIGH: u8 = 0xC4;
pub const BDSM_MASK: u32 = 0xFFF0_0000;
/// ASLS: where the firmware's OpRegion is, in memory.
pub const PCI_ASLS: u8 = 0xFC;

// Masked registers: the top 16 bits say which of the bottom 16 to change.

pub const fn masked_enable(bits: u32) -> u32 {
    bits << 16 | bits
}

pub const fn masked_disable(bits: u32) -> u32 {
    bits << 16
}

// Forcewake.

pub const FORCEWAKE_RENDER: u32 = 0xA278;
pub const FORCEWAKE_ACK_RENDER: u32 = 0x0D84;
pub const FORCEWAKE_GT: u32 = 0xA188;
pub const FORCEWAKE_ACK_GT: u32 = 0x13_0044;
pub const fn forcewake_video(n: u8) -> u32 {
    0xA540 + n as u32 * 4
}
pub const fn forcewake_ack_video(n: u8) -> u32 {
    0x0D50 + n as u32 * 4
}
pub const fn forcewake_video_enhance(n: u8) -> u32 {
    0xA560 + n as u32 * 4
}
pub const fn forcewake_ack_video_enhance(n: u8) -> u32 {
    0x0D70 + n as u32 * 4
}
/// The driver's (the kernel's) bit in a forcewake register.
pub const FORCEWAKE_KERNEL: u32 = 1 << 0;
/// The bit toggled to kick the power state machine when an
/// acknowledgement doesn't come.
pub const FORCEWAKE_KERNEL_FALLBACK: u32 = 1 << 15;
/// How long an acknowledgement may take.
pub const FORCEWAKE_TIMEOUT_US: u64 = 50_000;

// What the chip is: fuses, clocks, power.

/// RPM_CONFIG0: the crystal's frequency (bits 5:3). Always on.
pub const RPM_CONFIG0: u32 = 0x0D00;
/// CTC_MODE: which clock the timestamps come from (bit 0: not the crystal).
pub const CTC_MODE: u32 = 0xA26C;
/// GEN11_EU_DISABLE: one bit per pair of EUs, the same in every DSS.
pub const EU_DISABLE: u32 = 0x9134;
/// GEN11_GT_SLICE_ENABLE (bits 7:0).
pub const SLICE_ENABLE: u32 = 0x9138;
/// GEN12_GT_GEOMETRY_DSS_ENABLE: one bit per dual subslice.
pub const DSS_ENABLE: u32 = 0x913C;
/// GEN11_GT_VEBOX_VDBOX_DISABLE: video decode engines fused off (bits
/// 7:0), video enhancement ones (bits 19:16).
pub const VIDEO_DISABLE: u32 = 0x9140;

// The GT's sleep between jobs, RC6 (see `sleep`).

/// GEN6_RC_CONTROL: which sleep there is (RC6), whether the chip goes there
/// by its own timers, and how those count (GEN6_RC_CTL_EI_MODE(1)).
pub const RC_CONTROL: u32 = 0xA090;
pub const RC_CONTROL_RC6: u32 = 1 << 18;
pub const RC_CONTROL_TIMERS: u32 = 1 << 31;
pub const RC_CONTROL_BY_INTERVAL: u32 = 1 << 27;
/// GEN6_RC_STATE: where to go without the timers (RC_SW_TARGET_STATE: 4 is
/// RC6).
pub const RC_STATE: u32 = 0xA094;
pub const RC_STATE_RC6: u32 = 4 << 16;
/// GEN6_RC6_WAKE_RATE_LIMIT, GEN10_MEDIA_WAKE_RATE_LIMIT,
/// GEN6_RC_EVALUATION_INTERVAL, GEN6_RC_IDLE_HYSTERSIS, GEN6_RC_SLEEP and
/// GEN6_RC6_THRESHOLD: when the timers find the GT idle enough (in units of
/// 1.28 us).
pub const RC6_WAKE_RATE_LIMIT: u32 = 0xA09C;
pub const MEDIA_WAKE_RATE_LIMIT: u32 = 0xA0A0;
pub const RC_EVALUATION_INTERVAL: u32 = 0xA0A8;
pub const RC_IDLE_HYSTERESIS: u32 = 0xA0AC;
pub const RC_SLEEP: u32 = 0xA0B0;
pub const RC6_THRESHOLD: u32 = 0xA0B8;
/// GUC_MAX_IDLE_COUNT: the same for the chip's own small processor.
pub const GUC_MAX_IDLE_COUNT: u32 = 0xC3E4;
/// GEN9_MEDIA_PG_IDLE_HYSTERESIS and GEN9_RENDER_PG_IDLE_HYSTERESIS: how
/// long the media and render parts are idle before they alone lose power,
/// and GEN9_PG_ENABLE: which may (bit 0 render, 1 media, 2 the media
/// sampler, then two for each video decode engine).
pub const MEDIA_IDLE_HYSTERESIS: u32 = 0xA0C4;
pub const RENDER_IDLE_HYSTERESIS: u32 = 0xA0C8;
pub const POWER_GATING: u32 = 0xA210;
pub const POWER_GATING_RENDER: u32 = 1 << 0;
pub const POWER_GATING_MEDIA: u32 = 1 << 1;
pub const POWER_GATING_MEDIA_SAMPLER: u32 = 1 << 2;
pub const fn power_gating_video(n: u32) -> u32 {
    0b11 << (3 + 2 * n)
}
/// RC6_LOCATION and RC6_CTX_BASE: where the firmware has the chip keep its
/// registers while it sleeps. Always on.
pub const RC6_LOCATION: u32 = 0x0D40;
pub const RC6_CONTEXT_BASE: u32 = 0x0D48;
/// GEN6_GT_CORE_STATUS: how deep the GT sleeps now (bits 2:0). Always on.
pub const GT_CORE_STATUS: u32 = 0x13_8060;
/// GEN6_GT_GFX_RC6: how long it has slept, in units of 1.28 us. Always on.
pub const RC6_RESIDENCY: u32 = 0x13_8108;
/// GEN12_RPSTAT1: the speed the GT runs at now (bits 19:11, in 50/3 MHz).
/// Always on.
pub const RPSTAT1: u32 = 0x13_81B4;
/// GEN6_RP_STATE_CAP, in the MCHBAR mirror: the highest (RP0, bits 7:0),
/// most efficient (RP1, 15:8) and lowest (RPn, 23:16) speeds, in 50 MHz.
pub const RP_STATE_CAP: u32 = 0x14_5998;
/// GEN6_GDRST: resets parts of the GT; each bit clears itself when done.
pub const GDRST: u32 = 0x941C;
pub const GDRST_RENDER: u32 = 1 << 1;
pub const GDRST_BLITTER: u32 = 1 << 2;
/// GEN12_PAT_INDEX(n): what each of the eight cache settings a PPGTT entry
/// can pick means.
pub const fn pat_index(n: u32) -> u32 {
    0x4800 + n * 4
}
pub const PAT_WB: u32 = 3;
pub const PAT_WT: u32 = 2;
pub const PAT_WC: u32 = 1;
pub const PAT_UC: u32 = 0;
/// GEN12_RING_FAULT_REG: the last page fault (bit 0: valid; 2:1: its kind;
/// 10:3: what asked; 16:12: which engine), and GEN12_FAULT_TLB_DATA0 and 1:
/// the address's bits 43:12, then 47:44 and whether it's in the GGTT.
pub const RING_FAULT: u32 = 0xCEC4;
pub const RING_FAULT_VALID: u32 = 1 << 0;
pub const FAULT_ADDRESS_LOW: u32 = 0xCEB8;
pub const FAULT_ADDRESS_HIGH: u32 = 0xCEBC;
pub const FAULT_IN_GGTT: u32 = 1 << 4;
/// GEN12_GFX_TLB_INV_CR, GEN12_BLT_TLB_INV_CR and GEN12_OA_TLB_INV_CR:
/// writing 1 has the render engine, the blitter or the counters' unit drop
/// the translations it holds; it reads 0 once done.
pub const RENDER_TLB_INVALIDATE: u32 = 0xCED8;
pub const BLITTER_TLB_INVALIDATE: u32 = 0xCEE4;
pub const COUNTERS_TLB_INVALIDATE: u32 = 0xCEEC;
/// GEN12_CCS_AUX_INV and GEN12_BCS0_AUX_INV: writing 1 has an engine drop
/// what it holds of the compression tables; it reads 0 once done.
pub const RENDER_AUX_INVALIDATE: u32 = 0x4208;
pub const BLITTER_AUX_INVALIDATE: u32 = 0x4248;
/// MSG_IDLE_CS and MSG_IDLE_BCS: power domains an engine still waits for
/// (bits 13:9, where 29:25 say so too).
pub const RENDER_MESSAGE_IDLE: u32 = 0x8000;
pub const BLITTER_MESSAGE_IDLE: u32 = 0x800C;
/// GEN9_PWRGT_DOMAIN_STATUS: which are awake.
pub const POWER_DOMAIN_STATUS: u32 = 0xA2A0;

/// GEN12_GLOBAL_MOCS(n) and GEN9_LNCFCMOCS(n): what each MOCS entry means
/// to the last-level cache, and (two a register) to the L3.
pub const fn global_mocs(n: u32) -> u32 {
    0x4000 + n * 4
}
pub const fn l3_mocs(n: u32) -> u32 {
    0xB020 + n * 4
}

// Settings the workarounds change (see `settings`), under i915's names, as
// far as they say anything.

/// GEN8_MCR_SELECTOR: which of several like units a register's read from.
pub const MCR_SELECTOR: u32 = 0x0FDC;
pub const MCR_SLICE: u32 = 0xF << 27;
pub const MCR_SUBSLICE_SHIFT: u32 = 24;
pub const MCR_SUBSLICE: u32 = 0x7 << MCR_SUBSLICE_SHIFT;
pub const DFR_RATIO_AND_CHICKEN: u32 = 0x9550;
pub const DFR_DISABLE: u32 = 1 << 9;
pub const MISCCPCTL: u32 = 0x9424;
pub const DOP_CLOCK_GATE_RENDER: u32 = 1 << 1;
pub const GARBCNTL: u32 = 0xB004;
pub const BUS_HASH_CONTROL_EXCLUSION: u32 = 1 << 7;
pub const FF_THREAD_MODE: u32 = 0x20A0;
pub const FF_TESSELLATION_DOP_GATE_DISABLE: u32 = 1 << 19;
/// (Masked, as the rest are but for FF_MODE2 and WM_CHICKEN2.)
pub const CS_DEBUG_MODE1: u32 = 0x20EC;
pub const FF_DOP_CLOCK_GATE_DISABLE: u32 = 1 << 1;
pub const CS_DEBUG_MODE2: u32 = 0x20D8;
pub const INSTRUCTION_STATE_CACHE_INVALIDATE: u32 = 1 << 6;
pub const FF_SLICE_CS_CHICKEN1: u32 = 0x20E0;
pub const PER_CONTEXT_PREEMPTION_CONTROL: u32 = 1 << 14;
pub const ROW_CHICKEN2: u32 = 0xE4F4;
pub const DISABLE_EARLY_READ: u32 = 1 << 14;
pub const PUSH_CONSTANT_DEREF_HOLD_DISABLE: u32 = 1 << 8;
pub const ROW_CHICKEN4: u32 = 0xE48C;
pub const DISABLE_TDL_PUSH: u32 = 1 << 9;
pub const SAMPLER_MODE: u32 = 0xE18C;
pub const ENABLE_SMALL_PL: u32 = 1 << 15;
pub const INDIRECT_STATE_BASE_OVERRIDE: u32 = 1 << 0;
pub const CS_CHICKEN1: u32 = 0x2580;
pub const PREEMPT_GPGPU_LEVEL: u32 = 0b11 << 1;
pub const PREEMPT_GPGPU_THREAD_GROUP: u32 = 0b01 << 1;
pub const COMMON_SLICE_CHICKEN1: u32 = 0x7010;
pub const HIZ_CHICKEN: u32 = 0x7018;
pub const HZ_DEPTH_TEST_OPTIMIZATION_DISABLE: u32 = 1 << 13;
pub const COMMON_SLICE_CHICKEN4: u32 = 0x7300;
pub const DISABLE_TDC_LOAD_BALANCING: u32 = 1 << 6;
pub const COMMON_SLICE_CHICKEN3: u32 = 0x7304;
pub const DISABLE_CPS_AWARE_COLOR_PIPE: u32 = 1 << 9;
pub const FF_MODE2: u32 = 0x6604;
pub const FF_MODE2_TDS_TIMER_128: u32 = 4 << 16;
pub const FF_MODE2_GS_TIMER_224: u32 = 224 << 24;
pub const WM_CHICKEN2: u32 = 0x5584;
pub const WAIT_ON_DEPTH_STALL_DONE_DISABLE: u32 = 1 << 5;
pub const PS_INVOCATION_COUNT: u32 = 0x2348;

// The display (always on while the screen is lit). Of these, only
// PLANE_A_SURFACE is ever written.

/// TRANSCONF for pipe A (bit 31: on).
pub const PIPE_A_CONFIG: u32 = 0x7_0008;
/// PIPESRC for pipe A: (width - 1) << 16 | (height - 1).
pub const PIPE_A_SOURCE: u32 = 0x6_001C;
/// Plane 1 of pipe A: control (bit 31: on), stride (in 64 bytes), and the
/// GGTT address it shows.
pub const PLANE_A_CONTROL: u32 = 0x7_0180;
pub const PLANE_A_STRIDE: u32 = 0x7_0188;
pub const PLANE_A_SURFACE: u32 = 0x7_019C;
/// PLANE_CTL's fields: the pixels' format (32 bits, 8 a colour, is 4), how
/// they're laid out (0: row after row), compressed, flips that don't wait
/// for the vertical blank, turned round.
pub const PLANE_ENABLE: u32 = 1 << 31;
pub const PLANE_FORMAT: u32 = 0x1F << 23;
pub const PLANE_FORMAT_XRGB_8888: u32 = 4 << 24;
pub const PLANE_DECOMPRESSION: u32 = 1 << 15;
pub const PLANE_TILING: u32 = 7 << 10;
pub const PLANE_ASYNC_FLIP: u32 = 1 << 9;
pub const PLANE_ROTATION: u32 = 3;
/// PLANE_SIZE (as PIPESRC, but the height's on top), PLANE_OFFSET, and
/// PLANE_SURFLIVE: the address it shows now, where PLANE_SURF is what it
/// shows from the next vertical blank on.
pub const PLANE_A_SIZE: u32 = 0x7_0190;
pub const PLANE_A_OFFSET: u32 = 0x7_01A4;
pub const PLANE_A_SURFACE_LIVE: u32 = 0x7_01AC;
/// PIPE_FRMCOUNT_G4X: the pictures pipe A has shown.
pub const PIPE_A_FRAMES: u32 = 0x7_0040;
/// ILK_DPFC_CONTROL (bit 31: the picture's compressed as it's read, FBC),
/// and EDP_PSR_CTL and EDP_PSR2_CTL (bit 31: the panel shows its own copy
/// while nothing changes, PSR).
pub const COMPRESSION_CONTROL: u32 = 0x4_3208;
pub const PANEL_REFRESH_CONTROL: u32 = 0x6_0800;
pub const PANEL_REFRESH_2_CONTROL: u32 = 0x6_0900;
/// EDP_PSR_STATUS and EDP_PSR2_STATUS.
pub const PANEL_REFRESH_STATUS: u32 = 0x6_0840;
pub const PANEL_REFRESH_2_STATUS: u32 = 0x6_0940;
/// TRANS_HTOTAL and TRANS_VTOTAL for transcoder A: pixels a line and lines a
/// picture, all less one in bits 31:16, those seen in 15:0.
pub const TRANSCODER_HORIZONTAL: u32 = 0x6_0000;
pub const TRANSCODER_VERTICAL: u32 = 0x6_000C;
/// PLANE_WM(PIPE_A, PLANE_1, level), PLANE_WM_SAGV and PLANE_WM_TRANS: how
/// much of its picture the plane must have ready for the memory to go away
/// (bit 31: on; 26:14 lines; 12:0 blocks).
pub const fn plane_a_watermark(level: u32) -> u32 {
    0x7_0240 + level * 4
}
pub const PLANE_A_WATERMARK_SAGV: u32 = 0x7_0258;
pub const PLANE_A_WATERMARK_TRANSITION: u32 = 0x7_0268;
/// PLANE_BUF_CFG(PIPE_A, PLANE_1): the plane's part of the display's buffer
/// (bits 28:16 its last block, 12:0 its first).
pub const PLANE_A_BUFFER: u32 = 0x7_027C;
/// DISP_ARB_CTL2 (bit 3: IPC, reading ahead once there's room).
pub const DISPLAY_ARBITER: u32 = 0x4_5004;
pub const ARBITER_IPC: u32 = 1 << 3;
/// DC_STATE_EN: how deep the display may sleep by itself (bits 1:0); where
/// the DMC firmware's program and its stack's base would be, which that
/// takes; and TGL_DMC_DEBUG_DC5_COUNT and _DC6_COUNT, how often it did.
pub const DISPLAY_SLEEP: u32 = 0x4_5504;
pub const DMC_PROGRAM: u32 = 0x8_0000;
pub const DMC_STACK: u32 = 0x8_F074;
pub const DC5_COUNT: u32 = 0x10_1084;
pub const DC6_COUNT: u32 = 0x10_1088;

// The mailbox of the processor's power controller.

/// GEN6_PCODE_MAILBOX: bit 31 has it look at what's asked (bits 7:0), and
/// goes off once it has; 7:0 are then what went wrong.
pub const MAILBOX: u32 = 0x13_8124;
pub const MAILBOX_BUSY: u32 = 1 << 31;
pub const MAILBOX_ERROR: u32 = 0xFF;
/// GEN6_PCODE_DATA0 and GEN6_PCODE_DATA1: of what, and then the answer.
pub const MAILBOX_DATA_0: u32 = 0x13_8128;
pub const MAILBOX_DATA_1: u32 = 0x13_812C;
/// GEN9_PCODE_READ_MEM_LATENCY: how long the memory takes to answer, by
/// level, four a time (a byte each, in microseconds).
pub const MAILBOX_LATENCY: u32 = 0x6;
/// GEN12_PCODE_READ_SAGV_BLOCK_TIME_US: how long it doesn't while it
/// changes its speed.
pub const MAILBOX_SAGV_TIME: u32 = 0x23;

// Interrupts (all of these always answer).

/// GEN11_GFX_MSTR_IRQ: bit 31 lets the chip interrupt; the rest say which
/// part has something: 0 and 1 the engines, 16 the display.
pub const INTERRUPTS: u32 = 0x19_0010;
pub const INTERRUPTS_ON: u32 = 1 << 31;
pub const INTERRUPTS_OF_DISPLAY: u32 = 1 << 16;
/// GEN11_GT_INTR_DW(0): a bit for each engine (0: render, 15: the blitter)
/// with an interrupt; writing ones clears.
pub const ENGINES_INTERRUPTING: u32 = 0x19_0018;
pub const RENDER_INTERRUPT_BIT: u32 = 0;
pub const BLITTER_INTERRUPT_BIT: u32 = 15;
/// GEN11_RENDER_COPY_INTR_ENABLE, and GEN11_RCS0_RSVD_INTR_MASK and
/// GEN11_BCS_RSVD_INTR_MASK: which interrupts there are (in both halves of
/// the first, in the upper of the others, where ones keep them out).
pub const ENGINE_INTERRUPTS: u32 = 0x19_0030;
pub const RENDER_INTERRUPT_MASK: u32 = 0x19_0090;
pub const BLITTER_INTERRUPT_MASK: u32 = 0x19_00A0;
/// GT_RENDER_USER_INTERRUPT: MI_USER_INTERRUPT's.
pub const USER_INTERRUPT: u32 = 1;
/// GEN11_IIR_REG_SELECTOR(0): writing an engine's bit asks what it wants,
/// which GEN11_INTR_IDENTITY_REG(0) then says (bit 31: it's there; writing
/// that takes it).
pub const INTERRUPT_SELECTOR: u32 = 0x19_0070;
pub const INTERRUPT_IDENTITY: u32 = 0x19_0060;
pub const IDENTITY_VALID: u32 = 1 << 31;
/// GEN11_DISPLAY_INT_CTL: bit 31 lets the display interrupt; bit 16 says
/// pipe A has something.
pub const DISPLAY_INTERRUPTS: u32 = 0x4_4200;
pub const DISPLAY_INTERRUPTS_ON: u32 = 1 << 31;
pub const INTERRUPTS_OF_PIPE_A: u32 = 1 << 16;
/// GEN8_DE_PIPE_IMR, _IIR and _IER for pipe A: ones keep events out; what
/// happened (writing ones clears); which of those interrupt.
pub const PIPE_A_MASK: u32 = 0x4_4404;
pub const PIPE_A_HAPPENED: u32 = 0x4_4408;
pub const PIPE_A_INTERRUPTS: u32 = 0x4_440C;
/// GEN9_PIPE_PLANE1_FLIP_DONE and GEN8_PIPE_FIFO_UNDERRUN: the plane shows
/// what it was last told to; the display ran out of pixels to show.
pub const PIPE_FLIP_DONE: u32 = 1 << 3;
pub const PIPE_UNDERRUN: u32 = 1 << 31;
/// The interrupts nobody here waits for, zero to have none: the IERs of the
/// display's ports, its other units and hot plugging, of the other half of
/// the chipset (SDE), GU_MISC and the PCU; and GEN11_VCS_VECS_INTR_ENABLE,
/// GEN11_GUC_SG_INTR_ENABLE, GEN11_GPM_WGBOXPERF_INTR_ENABLE and
/// GEN11_CRYPTO_RSVD_INTR_ENABLE.
pub const OTHER_INTERRUPTS: [u32; 10] = [0x4_444C, 0x4_446C, 0x4_447C, 0xC_400C, 0x4_44FC, 0x4_44EC, 0x19_0034, 0x19_0038, 0x19_003C, 0x19_0040];

// Engines: where each one's registers start.

pub const RENDER_BASE: u32 = 0x0_2000;
pub const BLITTER_BASE: u32 = 0x2_2000;
/// GEN11_BSD_RING_BASE and GEN11_VEBOX_RING_BASE, and the next ones': video
/// decode engine n's and video enhancement engine n's.
pub const fn video_base(n: u8) -> u32 {
    0x1C_0000 + (n as u32 / 2) * 0x1_0000 + (n as u32 % 2) * 0x4000
}
pub const fn video_enhance_base(n: u8) -> u32 {
    0x1C_8000 + n as u32 * 0x1_0000
}

/// The engines' classes, in a context's descriptor.
pub const RENDER_ENGINE_CLASS: u32 = 0;
pub const COPY_ENGINE_CLASS: u32 = 3;

// An engine's registers, from its base.

pub const RING_TAIL: u32 = 0x30;
pub const RING_HEAD: u32 = 0x34;
pub const RING_START: u32 = 0x38;
pub const RING_CTL: u32 = 0x3C;
pub const RING_VALID: u32 = 1;
pub const RING_PSMI_CTL: u32 = 0x50;
/// How long it's idle before it says so.
pub const RING_MAX_IDLE: u32 = 0x54;
pub const WAIT_FOR_EVENT_POWER_DOWN_DISABLE: u32 = 1 << 7;
pub const RC_SEMAPHORE_IDLE_MESSAGE_DISABLE: u32 = 1 << 12;
pub const RING_ACTHD_UDW: u32 = 0x5C;
pub const RING_IPEIR: u32 = 0x64;
pub const RING_IPEHR: u32 = 0x68;
pub const RING_INSTDONE: u32 = 0x6C;
pub const RING_ACTHD: u32 = 0x74;
/// Where the engine's status page is, in the GGTT.
pub const RING_HWS_PGA: u32 = 0x80;
/// RING_CMD_BUF_CCTL, and RING_NOPID: a register that does nothing.
pub const RING_CMD_BUF_CCTL: u32 = 0x84;
pub const RING_NOPID: u32 = 0x94;
/// Which interrupts also write the status page (all masked: ~0).
pub const RING_HWSTAM: u32 = 0x98;
pub const RING_MI_MODE: u32 = 0x9C;
pub const STOP_RING: u32 = 1 << 8;
pub const MODE_IDLE: u32 = 1 << 9;
pub const RING_EIR: u32 = 0xB0;
pub const RING_EMR: u32 = 0xB4;
pub const RING_ESR: u32 = 0xB8;
/// RING_CMD_CCTL (masked): the MOCS entries for the engine's own accesses.
pub const RING_CMD_CCTL: u32 = 0xC4;
/// GEN8_R_PWR_CLK_STATE: how much of the render engine a context has
/// powered (bits 17:12: slices).
pub const RING_POWER_STATE: u32 = 0xC8;
pub const POWER_STATE_ENABLE: u32 = 1 << 31 | 1 << 18;
pub const POWER_STATE_SLICES_SHIFT: u32 = 12;
pub const RING_RESET_CTL: u32 = 0xD0;
pub const RESET_REQUEST: u32 = 1 << 0;
pub const RESET_READY: u32 = 1 << 1;
pub const RESET_CATASTROPHIC: u32 = 1 << 2;
/// BLIT_CCTL: the MOCS entries for blits whose commands name none.
pub const BLIT_CCTL: u32 = 0x204;
/// The engine's timestamp, and its upper half.
pub const RING_TIMESTAMP: u32 = 0x358;
pub const RING_TIMESTAMP_UDW: u32 = 0x35C;
pub const RING_EXECLIST_STATUS_LO: u32 = 0x234;
pub const RING_EXECLIST_STATUS_HI: u32 = 0x238;
/// RING_MODE_GEN7 (masked): bit 3 turns the legacy ring mode off, so the
/// engine takes execlists.
pub const RING_MODE: u32 = 0x29C;
pub const DISABLE_LEGACY_MODE: u32 = 1 << 3;
/// (And bit 10 stops it reading commands ahead.)
pub const PREFETCH_DISABLE: u32 = 1 << 10;
/// RING_CTX_TIMESTAMP: how long the context has run.
pub const RING_CONTEXT_TIMESTAMP: u32 = 0x3A8;
/// RING_FORCE_TO_NONPRIV: registers programs' batches may use too, each
/// with how.
pub const RING_FORCE_TO_NONPRIV: u32 = 0x4D0;
pub const ALLOWED_SLOTS: u32 = 12;
pub const ALLOW_READ_ONLY: u32 = 1 << 28;
pub const ALLOW_RANGE_OF_4: u32 = 1;
/// GEN8_RING_CS_GPR(0): the first of the engine's general registers.
pub const RING_GPR0: u32 = 0x600;
/// The context status buffer: entries 0-5, then 6-11.
pub const RING_CSB_0: u32 = 0x370;
pub const RING_CSB_6: u32 = 0x3C0;
/// RING_CONTEXT_STATUS_PTR (masked): the CSB's read (bits 11:8) and write
/// (3:0) pointers.
pub const RING_CSB_POINTERS: u32 = 0x3A0;
/// The execlist submit queue: two ports, each a descriptor's low and high
/// halves.
pub const RING_EXECLIST_SQ: u32 = 0x510;
/// RING_EXECLIST_CONTROL: writing EL_CTRL_LOAD sends the queue.
pub const RING_EXECLIST_CONTROL: u32 = 0x550;
pub const EXECLIST_LOAD: u32 = 1;

/// The context status buffer has 12 entries (Gen11 on).
pub const CSB_ENTRIES: u32 = 12;
/// Where the engine copies the CSB into its status page (dwords), and the
/// dword where it says which entry it wrote last.
pub const STATUS_PAGE_CSB: u32 = 0x10;
pub const STATUS_PAGE_CSB_WRITE: u32 = 0x2F;
