//! Stage 1: what the chip is. [`identity`] needs only its PCI configuration;
//! [`read`] reads its registers too: fuses, clocks, power saving, and what
//! the display is showing, with the GT woken (forcewake) while it does.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::forcewake::{self, Domain};
use crate::ids::{self, Platform};
use crate::regs::*;
use crate::{Hardware, ggtt, sleep};

/// What the PCI configuration space says.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pci {
    pub device: u16,
    pub revision: u8,
    /// The command register: bit 1 memory decoding, bit 2 bus mastering.
    pub command: u16,
    pub bar0: u64,
    pub bar2: u64,
    pub gmch_control: u16,
    pub bdsm: u64,
}

impl Pci {
    pub fn decodes_memory(&self) -> bool {
        self.command & 2 != 0
    }

    pub fn bus_master(&self) -> bool {
        self.command & 4 != 0
    }
}

/// Where Genesis draws: the firmware's framebuffer.
#[derive(Clone, Copy, Debug)]
pub struct Screen {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes a row.
    pub pitch: u32,
}

/// What the PCI configuration alone says.
pub fn identity(pci: &Pci, platform: &Platform) -> Vec<String> {
    let (major, minor) = platform.graphics;
    let mut lines = Vec::new();
    lines.push(format!(
        "{}'s graphics (PCI ID 8086:{:04x}, revision {:02x}): graphics version {major}.{minor} (Xe-LP), display version {}",
        platform.name, pci.device, pci.revision, platform.display
    ));
    lines.push(format!("Registers (BAR0) at {:#x}, aperture (BAR2) at {:#x}", pci.bar0, pci.bar2));
    lines.push(format!(
        "GGTT: {} MiB of GPU addresses; stolen memory: {} MiB at {:#x} (GMCH_CTRL {:#06x})",
        ggtt::size(pci.gmch_control) >> 20,
        ggtt::stolen_size(pci.gmch_control) >> 20,
        pci.bdsm,
        pci.gmch_control
    ));
    let on = |yes: bool| if yes { "on" } else { "off" };
    lines.push(format!("Memory decoding {}, bus mastering {}", on(pci.decodes_memory()), on(pci.bus_master())));
    lines
}

/// The fuses: which parts of the GT the chip has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fuses {
    pub slices: u32,
    /// One bit per dual subslice.
    pub dss: u32,
    pub eus_per_dss: u32,
    pub eus: u32,
    /// Video decode and enhancement engines present (bit n: engine n).
    pub video: u8,
    pub video_enhance: u8,
}

/// Decodes the fuse registers as i915's `gen12_sseu_info_init` does: up to
/// 6 dual subslices of 16 EUs, each bit of EU_DISABLE a pair of EUs.
pub fn fuses(platform: &Platform, slice_enable: u32, dss_enable: u32, eu_disable: u32, video_disable: u32) -> Fuses {
    let dss = dss_enable & 0x3F;
    let eus_per_dss = 2 * (!eu_disable & 0xFF).count_ones();
    Fuses {
        slices: (slice_enable & 0xFF).count_ones(),
        dss,
        eus_per_dss,
        eus: dss.count_ones() * eus_per_dss,
        video: platform.video & !(video_disable as u8),
        video_enhance: platform.video_enhance & !((video_disable >> 16) as u8 & 0xF),
    }
}

/// Reads them. The GT must be awake.
pub fn read_fuses(hw: &mut impl Hardware, platform: &Platform) -> Fuses {
    fuses(platform, hw.read(SLICE_ENABLE), hw.read(DSS_ENABLE), hw.read(EU_DISABLE), hw.read(VIDEO_DISABLE))
}

fn engines(fuses: &Fuses) -> String {
    let list = |mask: u8| (0..8).filter(|n| mask & 1 << n != 0).map(|n| format!("{n}")).collect::<Vec<_>>().join(" and ");
    let mut text = String::from("render, blitter");
    if fuses.video != 0 {
        text += &format!(", video decode {}", list(fuses.video));
    }
    if fuses.video_enhance != 0 {
        text += &format!(", video enhancement {}", list(fuses.video_enhance));
    }
    text
}

/// The crystal's frequency, from RPM_CONFIG0 (bits 5:3).
pub fn crystal(rpm_config0: u32) -> &'static str {
    match (rpm_config0 >> 3) & 7 {
        0 => "24 MHz",
        1 => "19.2 MHz",
        2 => "38.4 MHz",
        3 => "25 MHz",
        _ => "unknown",
    }
}

/// How fast the engines' timestamps count, as i915's
/// `gen11_read_clock_frequency` works it out: the crystal's frequency,
/// halved up to three times. (0 if it's not known: a clock that isn't the
/// crystal's, or a crystal i915 doesn't know.)
pub fn timestamp_hz(ctc_mode: u32, rpm_config0: u32) -> u32 {
    let crystal = match (rpm_config0 >> 3) & 7 {
        0 => 24_000_000,
        1 => 19_200_000,
        2 => 38_400_000,
        3 => 25_000_000,
        _ => 0,
    };
    if ctc_mode & 1 != 0 { 0 } else { crystal >> (3 - (rpm_config0 >> 1 & 3)) }
}

/// The render engine's timestamp now, waking the chip for it. `None` if it
/// doesn't wake.
pub fn timestamp(hw: &mut impl Hardware) -> Option<u64> {
    forcewake::get_render_and_gt(hw).ok()?;
    let now = timestamp_awake(hw);
    forcewake::put_render_and_gt(hw);
    Some(now)
}

/// The same, of a chip that's kept awake.
pub fn timestamp_awake(hw: &mut impl Hardware) -> u64 {
    let (low, high) = (RENDER_BASE + RING_TIMESTAMP, RENDER_BASE + RING_TIMESTAMP_UDW);
    let (before, mut lower, upper) = (hw.read(high), hw.read(low), hw.read(high));
    if upper != before {
        // The lower half ran over between the two.
        lower = hw.read(low);
    }
    (upper as u64) << 32 | lower as u64
}

/// The GT's speed now, in MHz, from GEN12_RPSTAT1 (0 while it sleeps).
pub fn speed_now(rpstat1: u32) -> u32 {
    (((rpstat1 >> 11) & 0x1FF) * 50 + 1) / 3
}

/// The highest, most efficient and lowest speeds, in MHz, from
/// RP_STATE_CAP.
pub fn speeds(rp_state_cap: u32) -> (u32, u32, u32) {
    let mhz = |shift: u32| (rp_state_cap >> shift & 0xFF) * 50;
    (mhz(0), mhz(8), mhz(16))
}

/// What the display shows: pipe A and its first plane. These registers
/// are always on while the screen is lit; they're only read.
fn display(hw: &mut impl Hardware, pci: &Pci, screen: Option<Screen>) -> String {
    let on = |bits: u32| if bits & 1 << 31 != 0 { "on" } else { "off" };
    let transcoder = hw.read(PIPE_A_CONFIG);
    let control = hw.read(PLANE_A_CONTROL);
    if control & 1 << 31 == 0 {
        return format!("Screen: pipe A's plane 1 is off (transcoder A {}): the panel is on another pipe", on(transcoder));
    }
    let source = hw.read(PIPE_A_SOURCE);
    let (width, height) = ((source >> 16) + 1, (source & 0xFFFF) + 1);
    let stride = (hw.read(PLANE_A_STRIDE) & 0xFFF) * 64;
    let surface = hw.read(PLANE_A_SURFACE) & !0xFFF;
    let mut text = format!(
        "Screen: pipe A, {width} x {height} (transcoder A {}); plane 1 on, {stride} bytes a row, at GGTT {surface:#x}",
        on(transcoder)
    );
    if let Some(screen) = screen {
        let offset = screen.address.wrapping_sub(pci.bar2);
        if screen.address >= pci.bar2 && offset == surface as u64 && screen.pitch == stride {
            text += "; Genesis draws there (through the aperture)";
        } else {
            text += &format!("; Genesis draws at {:#x}, {} bytes a row", screen.address, screen.pitch);
        }
    }
    text
}

/// How long [`read`] watches whether the GT sleeps, in microseconds.
const WATCH_US: u64 = 1_000_000;

/// Reads the chip, waking the GT and render domains meanwhile, after a
/// second of watching whether it slept. Returns what it found, line by line.
pub fn read(hw: &mut impl Hardware, pci: &Pci, platform: &Platform, screen: Option<Screen>) -> Vec<String> {
    let mut lines = Vec::new();
    // Always on: clocks, and the display.
    let rpm = hw.read(RPM_CONFIG0);
    let (highest, efficient, lowest) = speeds(hw.read(RP_STATE_CAP));
    let asleep = speed_now(hw.read(RPSTAT1));
    let before = [Domain::Gt, Domain::Render].map(|domain| domain.peek(hw));
    lines.push(format!(
        "Clocks: crystal {}; the GPU runs at {lowest} to {highest} MHz ({efficient} MHz most efficiently), {asleep} MHz before waking it",
        crystal(rpm)
    ));
    lines.push(display(hw, pci, screen));
    // (Before anything wakes it.)
    let (slept, micros) = sleep::watch(hw, WATCH_US);
    let line = sleep::line(hw.sleeps(), slept, micros);
    let depth = sleep::depth(hw.read(GT_CORE_STATUS));

    // Woken: fuses and power saving.
    let woken = match forcewake::get_render_and_gt(hw) {
        Ok(woken) => woken,
        Err((domain, problem)) => {
            let (request, ack) = before[if domain == Domain::Gt { 0 } else { 1 }];
            lines.push(format!(
                "Forcewake: the {} domain didn't wake: {} (its request and acknowledgement read {request:#010x} and {ack:#010x} before)",
                domain.name(),
                problem.text()
            ));
            return lines;
        }
    };
    let fuses = read_fuses(hw, platform);
    let [rc_control, rc_state, gating, threshold] = [RC_CONTROL, RC_STATE, POWER_GATING, RC6_THRESHOLD].map(|register| hw.read(register));
    let awake = speed_now(hw.read(RPSTAT1));
    forcewake::put_render_and_gt(hw);
    let after = [Domain::Gt, Domain::Render].map(|domain| domain.peek(hw));

    let woke = |w: &forcewake::Woken| format!("{} in {} us{}", w.domain.name(), w.micros, if w.fallback { " (with the fallback bit)" } else { "" });
    lines.push(format!("Forcewake: woke {} and {}, then let them sleep", woke(&woken[0]), woke(&woken[1])));
    lines.push(format!(
        "Forcewake registers (request, acknowledgement): GT {:#x}, {:#x} before, {:#x}, {:#x} after; render {:#x}, {:#x} before, {:#x}, {:#x} after",
        before[0].0, before[0].1, after[0].0, after[0].1, before[1].0, before[1].1, after[1].0, after[1].1
    ));
    lines.push(format!(
        "Fuses: {} slice, {} dual subslices (mask {:#04x}) of {} EUs: {} EUs ({})",
        fuses.slices,
        fuses.dss.count_ones(),
        fuses.dss,
        fuses.eus_per_dss,
        fuses.eus,
        ids::marketing_name(fuses.eus)
    ));
    lines.push(format!("Engines: {}", engines(&fuses)));
    lines.push(format!("{line}; it was {depth} before waking it, and runs at {awake} MHz while awake"));
    let [location, base] = [RC6_LOCATION, RC6_CONTEXT_BASE].map(|register| hw.read(register));
    lines.push(format!(
        "RC6 is {} (RC_CONTROL {rc_control:#010x}, RC_STATE {rc_state:#010x}, PG_ENABLE {gating:#x}, RC6_THRESHOLD {threshold}); the memory for it is at {:#x} (RC6_LOCATION {location:#x})",
        sleep::mode(rc_control, rc_state),
        base & !0xF
    ));
    lines.push(format!("GGTT: {}", ggtt::summary(hw, ggtt::size(pci.gmch_control))));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;

    #[test]
    fn decodes_fuses() {
        let adl = ids::lookup(0x46A3).unwrap();
        // 4 of 6 dual subslices, all 8 pairs of EUs: 64 EUs. Video decode
        // 1 and 3 fused off.
        let f = fuses(&adl, 1, 0x0F, 0x00, 0b1010);
        assert_eq!((f.slices, f.dss, f.eus_per_dss, f.eus), (1, 0x0F, 16, 64));
        assert_eq!((f.video, f.video_enhance), (0b101, 1));
        assert_eq!(engines(&f), "render, blitter, video decode 0 and 2, video enhancement 0");
        // 96 EUs: 6 of 16.
        assert_eq!(fuses(&adl, 1, 0x3F, 0, 0).eus, 96);
        // Pairs fused off.
        assert_eq!(fuses(&adl, 1, 0x03, 0xC0, 0).eus, 24);
    }

    #[test]
    fn clocks() {
        assert_eq!(crystal(2 << 3), "38.4 MHz");
        assert_eq!(speeds(6 << 16 | 8 << 8 | 28), (1400, 400, 300));
        assert_eq!(speed_now(84 << 11), 1400);
        assert_eq!(speed_now(20 << 11), 333);
    }

    #[test]
    fn reads_a_simulated_chip() {
        let mut sim = Sim::new();
        let pci = sim.pci();
        let platform = ids::lookup(pci.device).unwrap();
        let screen = Screen { address: pci.bar2, width: 1920, height: 1080, pitch: 7680 };
        let lines = read(&mut sim, &pci, &platform, Some(screen));
        let text = lines.join("\n");
        eprintln!("{text}");
        assert!(text.contains("64 EUs (Intel UHD Graphics)"), "{text}");
        assert!(text.contains("pipe A, 1920 x 1080 (transcoder A on)"), "{text}");
        assert!(text.contains("Genesis draws there"), "{text}");
        assert!(text.contains("100 to 1400 MHz"), "{text}");
        assert!(text.contains("The GT slept (RC6) 0.0% of 1.0 s (as the firmware left it") && text.contains("RC6 is off"), "{text}");
        // Forcewake was given back.
        assert_eq!(sim.read(FORCEWAKE_GT) & FORCEWAKE_KERNEL, 0);
        assert_eq!(sim.read(FORCEWAKE_RENDER) & FORCEWAKE_KERNEL, 0);
        // And one whose firmware lets it sleep.
        let mut sim = Sim::new();
        sim.leave_sleeping();
        let text = read(&mut sim, &pci, &platform, Some(screen)).join("\n");
        let share = text.split("The GT slept (RC6) ").nth(1).and_then(|rest| rest.split('.').next()?.parse::<u32>().ok());
        assert!(share.is_some_and(|share| share >= 80) && text.contains("RC6 is on, by the chip's timers"), "{text}");
    }
}
