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
/// GEN6_RC_CONTROL and GEN6_RC_STATE: the GT's power saving (RC6).
pub const RC_CONTROL: u32 = 0xA090;
pub const RC_CONTROL_RC6: u32 = 1 << 18;
pub const RC_STATE: u32 = 0xA094;
/// GEN12_RPSTAT1: the speed the GT runs at now (bits 19:11, in 50/3 MHz).
/// Always on.
pub const RPSTAT1: u32 = 0x13_81B4;
/// GEN6_RP_STATE_CAP, in the MCHBAR mirror: the highest (RP0, bits 7:0),
/// most efficient (RP1, 15:8) and lowest (RPn, 23:16) speeds, in 50 MHz.
pub const RP_STATE_CAP: u32 = 0x14_5998;
/// GEN6_GDRST: resets parts of the GT; each bit clears itself when done.
pub const GDRST: u32 = 0x941C;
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
/// GEN12_RING_FAULT_REG: the last page fault (bit 0: valid).
pub const RING_FAULT: u32 = 0xCEC4;

// The display, read only (always on while the screen is lit).

/// TRANSCONF for pipe A (bit 31: on).
pub const PIPE_A_CONFIG: u32 = 0x7_0008;
/// PIPESRC for pipe A: (width - 1) << 16 | (height - 1).
pub const PIPE_A_SOURCE: u32 = 0x6_001C;
/// Plane 1 of pipe A: control (bit 31: on), stride (in 64 bytes), and the
/// GGTT address it shows.
pub const PLANE_A_CONTROL: u32 = 0x7_0180;
pub const PLANE_A_STRIDE: u32 = 0x7_0188;
pub const PLANE_A_SURFACE: u32 = 0x7_019C;

// Engines: where each one's registers start.

pub const RENDER_BASE: u32 = 0x0_2000;
pub const BLITTER_BASE: u32 = 0x2_2000;

/// The copy engines' class, in a context's ID.
pub const COPY_ENGINE_CLASS: u32 = 3;

// An engine's registers, from its base.

pub const RING_TAIL: u32 = 0x30;
pub const RING_HEAD: u32 = 0x34;
pub const RING_START: u32 = 0x38;
pub const RING_CTL: u32 = 0x3C;
pub const RING_VALID: u32 = 1;
pub const RING_ACTHD_UDW: u32 = 0x5C;
pub const RING_IPEIR: u32 = 0x64;
pub const RING_IPEHR: u32 = 0x68;
pub const RING_INSTDONE: u32 = 0x6C;
pub const RING_ACTHD: u32 = 0x74;
/// Where the engine's status page is, in the GGTT.
pub const RING_HWS_PGA: u32 = 0x80;
/// Which interrupts also write the status page (all masked: ~0).
pub const RING_HWSTAM: u32 = 0x98;
pub const RING_MI_MODE: u32 = 0x9C;
pub const STOP_RING: u32 = 1 << 8;
pub const MODE_IDLE: u32 = 1 << 9;
pub const RING_EIR: u32 = 0xB0;
pub const RING_EMR: u32 = 0xB4;
pub const RING_ESR: u32 = 0xB8;
pub const RING_RESET_CTL: u32 = 0xD0;
pub const RESET_REQUEST: u32 = 1 << 0;
pub const RESET_READY: u32 = 1 << 1;
pub const RESET_CATASTROPHIC: u32 = 1 << 2;
/// The engine's timestamp, and its upper half.
pub const RING_TIMESTAMP: u32 = 0x358;
pub const RING_TIMESTAMP_UDW: u32 = 0x35C;
pub const RING_EXECLIST_STATUS_LO: u32 = 0x234;
pub const RING_EXECLIST_STATUS_HI: u32 = 0x238;
/// RING_MODE_GEN7 (masked): bit 3 turns the legacy ring mode off, so the
/// engine takes execlists.
pub const RING_MODE: u32 = 0x29C;
pub const DISABLE_LEGACY_MODE: u32 = 1 << 3;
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
