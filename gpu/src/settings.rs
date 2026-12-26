//! What the chip must be set to before programs' work runs on it, as i915
//! sets an Alder Lake-P: what its cache settings mean (the PAT, and the
//! MOCS table commands and surfaces pick from by index), and the
//! workarounds for its known faults (`gt/intel_mocs.c`, `gt/intel_gtt.c`,
//! `gt/intel_workarounds.c`). Registers that keep their value until the
//! chip loses power are set once ([`set_chip`]); an engine's own are set
//! again after each reset of it ([`set_engine`]); a context's are loaded by
//! its first commands ([`context_registers`]) and saved with it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::regs::*;
use crate::{Hardware, ppgtt};

/// The MOCS entry for memory no cache keeps, which i915 has engines use
/// where a command names none.
pub const MOCS_UNCACHED: u32 = 3;
/// How many there are.
const MOCS_ENTRIES: usize = 64;

/// A MOCS entry: how the last-level cache treats the memory (a
/// GEN12_GLOBAL_MOCS register), and the GPU's own L3 (half a
/// GEN9_LNCFCMOCS one).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Mocs(u32, u16);

/// i915's `gen12_mocs_table`; the entries it leaves out are as entry 2.
fn mocs(index: usize) -> Mocs {
    const UNCACHED: u32 = 1 | 1 << 2;
    const CACHED: u32 = 3 | 1 << 2;
    // How old what's cached counts as, when the cache makes room.
    const fn age(n: u32) -> u32 {
        n << 4
    }
    const NO_ALLOCATE_ON_MISS: u32 = 1 << 6;
    // Skipping: how much of the cache it may take.
    const REVERSED: u32 = 1 << 7;
    const fn skip(n: u32) -> u32 {
        n << 8
    }
    const L3_NO: u16 = 1 << 4;
    const L3: u16 = 3 << 4;
    let (control, l3) = match index {
        3 => (UNCACHED, L3_NO),
        4 => (UNCACHED, L3),
        5 => (CACHED | age(3), L3_NO),
        6 => (CACHED | age(1), L3_NO),
        7 => (CACHED | age(1), L3),
        8 => (CACHED | age(2), L3_NO),
        9 => (CACHED | age(2), L3),
        10 => (CACHED | age(3) | NO_ALLOCATE_ON_MISS, L3_NO),
        11 => (CACHED | age(3) | NO_ALLOCATE_ON_MISS, L3),
        12 => (CACHED | age(1) | NO_ALLOCATE_ON_MISS, L3_NO),
        13 => (CACHED | age(1) | NO_ALLOCATE_ON_MISS, L3),
        14 => (CACHED | age(2) | NO_ALLOCATE_ON_MISS, L3_NO),
        15 => (CACHED | age(2) | NO_ALLOCATE_ON_MISS, L3),
        // Past the last-level cache altogether.
        16 => (UNCACHED | 1 << 14, L3_NO),
        17 => (UNCACHED | 1 << 14, L3),
        // Snooping itself.
        18 => (CACHED | age(3) | 3 << 17, L3),
        19 => (CACHED | age(3) | skip(7), L3),
        20 => (CACHED | age(3) | skip(3), L3),
        21 => (CACHED | age(3) | skip(1), L3),
        22 => (CACHED | age(3) | REVERSED | skip(3), L3),
        23 => (CACHED | age(3) | REVERSED | skip(7), L3),
        // (48 to 51: with the data port's own cache too.)
        48 => (CACHED | age(3), L3),
        49 => (UNCACHED, L3),
        50 => (CACHED | age(3), L3_NO),
        51 => (UNCACHED, L3_NO),
        // The hardware's own: compression data, and what's shown.
        60 | 62 | 63 => (CACHED | age(3), L3_NO),
        61 => (UNCACHED, L3),
        _ => (CACHED | age(3), L3),
    };
    Mocs(control, l3)
}

/// A register set by a workaround: `clear` these bits, then set `set`. A
/// masked register's are set by the write itself (`set` has the mask), so
/// it needn't be read first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Setting {
    pub register: u32,
    pub clear: u32,
    pub set: u32,
    /// The bits that must read back as set, or 0 if it can't be told.
    pub check: u32,
}

const fn enable(register: u32, bits: u32) -> Setting {
    Setting { register, clear: 0, set: masked_enable(bits), check: bits }
}

/// A field of a masked register, to be `value`.
const fn field(register: u32, mask: u32, value: u32) -> Setting {
    Setting { register, clear: 0, set: mask << 16 | value, check: mask }
}

const fn change(register: u32, clear: u32, set: u32) -> Setting {
    Setting { register, clear: clear | set, set, check: clear | set }
}

impl Setting {
    /// What to write, where it said `before`.
    fn value(&self, before: u32) -> u32 {
        before & !self.clear | self.set
    }

    /// Whether it needs to be read before it's written.
    fn reads(&self) -> bool {
        self.clear != 0 && self.clear != u32::MAX
    }

    fn holds(&self, now: u32) -> bool {
        now & self.check == self.set & self.check
    }

    fn apply(&self, hw: &mut impl Hardware) {
        let before = if self.reads() { hw.read(self.register) } else { 0 };
        if !self.reads() || self.value(before) != before {
            hw.write(self.register, self.value(before));
        }
    }
}

/// The chip's: `gen12_gt_workarounds_init`, without the video engines' one,
/// as those stay off. `dss`: the first dual subslice there is, which the
/// registers there are several of are read from.
fn chip_settings(dss: u32) -> [Setting; 3] {
    [
        change(MCR_SELECTOR, MCR_SLICE | MCR_SUBSLICE, dss << MCR_SUBSLICE_SHIFT),
        // Wa_14011059788.
        change(DFR_RATIO_AND_CHICKEN, 0, DFR_DISABLE),
        // Wa_14015795083. (Some computers' firmware locks this one.)
        Setting { check: 0, ..change(MISCCPCTL, DOP_CLOCK_GATE_RENDER, 0) },
    ]
}

/// The render engine's: `engine_fake_wa_init`,
/// `add_render_compute_tuning_settings` and `rcs_engine_wa_init`.
const RENDER_SETTINGS: [Setting; 8] = [
    command_cache_setting(RENDER_BASE),
    change(GARBCNTL, BUS_HASH_CONTROL_EXCLUSION, 0),
    // Wa_1606700617, Wa_22010271021, Wa_14010826681.
    enable(CS_DEBUG_MODE1, FF_DOP_CLOCK_GATE_DISABLE),
    // Wa_1606931601 and Wa_1409804808.
    enable(ROW_CHICKEN2, DISABLE_EARLY_READ | PUSH_CONSTANT_DEREF_HOLD_DISABLE),
    // Wa_14010919138.
    change(FF_THREAD_MODE, 0, FF_TESSELLATION_DOP_GATE_DISABLE),
    // Wa_1406941453, and border colours found from the dynamic state's base
    // even for samplers that aren't bound, which Mesa relies on.
    enable(SAMPLER_MODE, ENABLE_SMALL_PL | INDIRECT_STATE_BASE_OVERRIDE),
    // Wa_14010229206.
    enable(ROW_CHICKEN4, DISABLE_TDL_PUSH),
    // Wa_1607297627.
    enable(RENDER_BASE + RING_PSMI_CTL, WAIT_FOR_EVENT_POWER_DOWN_DISABLE | RC_SEMAPHORE_IDLE_MESSAGE_DISABLE),
];
/// Not a workaround: programs pick how work may be interrupted.
const PREEMPTION_PER_CONTEXT: Setting = enable(FF_SLICE_CS_CHICKEN1, PER_CONTEXT_PREEMPTION_CONTROL);

/// The MOCS entry for a command streamer's own reads and writes
/// (RING_CMD_CCTL): uncached.
const fn command_cache_setting(base: u32) -> Setting {
    const INDEX: u32 = MOCS_UNCACHED << 1;
    field(base + RING_CMD_CCTL, 0x3FFF, INDEX << 7 | INDEX)
}

/// The registers a program's render batches may use besides those the
/// command streamer always lets them (`tgl_whitelist_build`).
const RENDER_ALLOWED: [u32; 4] = [
    // The four counts from there on, to read.
    PS_INVOCATION_COUNT | ALLOW_READ_ONLY | ALLOW_RANGE_OF_4,
    COMMON_SLICE_CHICKEN1,
    HIZ_CHICKEN,
    COMMON_SLICE_CHICKEN3,
];

/// Sets the cache settings and the chip's own workarounds. Every register
/// read here and in [`set_engine`] is in the render or GT domain, which
/// must be awake. Returns what didn't take.
pub fn set_chip(hw: &mut impl Hardware) -> Vec<String> {
    for (n, &value) in ppgtt::PAT.iter().enumerate() {
        hw.write(pat_index(n as u32), value);
    }
    for index in 0..MOCS_ENTRIES {
        hw.write(global_mocs(index as u32), mocs(index).0);
    }
    set_l3(hw);
    let dss = hw.read(DSS_ENABLE).trailing_zeros().min(7);
    let settings = chip_settings(dss);
    settings.iter().for_each(|setting| setting.apply(hw));
    let mut wrong = not_taken(hw, &settings);
    for (n, &value) in ppgtt::PAT.iter().enumerate() {
        note(&mut wrong, "PAT", pat_index(n as u32), hw.read(pat_index(n as u32)), value);
    }
    for index in 0..MOCS_ENTRIES {
        let register = global_mocs(index as u32);
        note(&mut wrong, "MOCS", register, hw.read(register), mocs(index).0);
    }
    wrong
}

fn note(wrong: &mut Vec<String>, what: &str, register: u32, now: u32, wanted: u32) {
    if now != wanted {
        wrong.push(format!("{what} register {register:#x} reads {now:#x}, not {wanted:#x}"));
    }
}

/// The L3's half of the MOCS table, two entries a register. Lost when the
/// render engine is reset.
fn set_l3(hw: &mut impl Hardware) {
    for pair in 0..MOCS_ENTRIES / 2 {
        let (low, high) = (mocs(pair * 2).1, mocs(pair * 2 + 1).1);
        hw.write(l3_mocs(pair as u32), low as u32 | (high as u32) << 16);
    }
}

fn not_taken(hw: &mut impl Hardware, settings: &[Setting]) -> Vec<String> {
    let mut wrong = Vec::new();
    for setting in settings {
        let now = hw.read(setting.register);
        if !setting.holds(now) {
            wrong.push(format!("register {:#x} reads {now:#x} where {:#x} should be {:#x}", setting.register, setting.check, setting.set & setting.check));
        }
    }
    wrong
}

/// Sets the engine at `base` up, new or just reset: its workarounds and
/// which registers programs may use. Returns what didn't take.
pub fn set_engine(hw: &mut impl Hardware, base: u32) -> Vec<String> {
    let mut settings = Vec::new();
    let mut allowed = Vec::new();
    if base == RENDER_BASE {
        settings.extend(RENDER_SETTINGS);
        settings.push(PREEMPTION_PER_CONTEXT);
        allowed.extend(RENDER_ALLOWED);
    } else {
        settings.push(command_cache_setting(base));
        allowed.push(base + RING_CONTEXT_TIMESTAMP | ALLOW_READ_ONLY);
    }
    settings.iter().for_each(|setting| setting.apply(hw));
    // The rest of the slots name a register that does nothing.
    for slot in 0..ALLOWED_SLOTS {
        let register = allowed.get(slot as usize).copied().unwrap_or(base + RING_NOPID);
        hw.write(base + RING_FORCE_TO_NONPRIV + slot * 4, register);
    }
    if base == RENDER_BASE {
        set_l3(hw);
    }
    not_taken(hw, &settings)
}

/// The registers a new context of the engine at `base` loads first, saved
/// with it from then on, and what goes in each: `gen12_ctx_workarounds_init`
/// and `gen12_ctx_gt_mocs_init`.
pub fn context_registers(hw: &mut impl Hardware, base: u32) -> Vec<(u32, u32)> {
    let settings: &[Setting] = if base == RENDER_BASE {
        &[
            // Wa_1409142259 and ten more.
            enable(COMMON_SLICE_CHICKEN3, DISABLE_CPS_AWARE_COLOR_PIPE),
            // WaDisableGPGPUMidThreadPreemption.
            field(CS_CHICKEN1, PREEMPT_GPGPU_LEVEL, PREEMPT_GPGPU_THREAD_GROUP),
            // Wa_16011163337, Wa_1604555607, Wa_1608008084: what it reads
            // as can't be trusted, so all of it is written.
            Setting { register: FF_MODE2, clear: u32::MAX, set: FF_MODE2_TDS_TIMER_128 | FF_MODE2_GS_TIMER_224, check: 0 },
            // Wa_1806527549.
            enable(HIZ_CHICKEN, HZ_DEPTH_TEST_OPTIMIZATION_DISABLE),
            // Wa_1606376872.
            enable(COMMON_SLICE_CHICKEN4, DISABLE_TDC_LOAD_BALANCING),
            change(WM_CHICKEN2, 0, WAIT_ON_DEPTH_STALL_DONE_DISABLE),
        ]
    } else {
        // Blits whose commands don't say: uncached.
        const INDEX: u32 = MOCS_UNCACHED << 1;
        &[change(BLITTER_BASE + BLIT_CCTL, 0x7F7F, INDEX << 8 | INDEX)]
    };
    settings
        .iter()
        .map(|setting| {
            let before = if setting.reads() { hw.read(setting.register) } else { 0 };
            (setting.register, setting.value(before))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_settings() {
        // As i915's macros come out: uncached; cached, with and without L3.
        assert_eq!(mocs(3), Mocs(0x5, 0x10));
        assert_eq!(mocs(2), Mocs(0x37, 0x30));
        assert_eq!(mocs(5), Mocs(0x37, 0x10));
        assert_eq!(mocs(11), Mocs(0x77, 0x30));
        assert_eq!(mocs(16), Mocs(0x4005, 0x10));
        assert_eq!(mocs(18), Mocs(0x6_0037, 0x30));
        assert_eq!(mocs(23), Mocs(0x7B7, 0x30));
        assert_eq!(mocs(61), Mocs(0x5, 0x30));
        // One left out.
        assert_eq!(mocs(30), mocs(2));
    }

    #[test]
    fn settings() {
        // i915's CMD_CCTL_MOCS_OVERRIDE(3, 3), masked.
        assert_eq!(command_cache_setting(RENDER_BASE), Setting { register: 0x20C4, clear: 0, set: 0x3FFF_0306, check: 0x3FFF });
        let setting = change(0x9424, 2, 0);
        assert_eq!(setting.value(0xF), 0xD);
        assert!(setting.holds(0xD) && !setting.holds(0xF));
        let masked = enable(0x20EC, 2);
        assert_eq!(masked.value(0), 0x2_0002);
        assert!(masked.holds(0x2) && !masked.holds(0x1));
    }
}
