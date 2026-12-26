//! What's on the screen: the display as the firmware left it, and showing
//! another picture instead, by a page flip. Of the display's registers,
//! this writes one, PLANE_SURF: the address of what plane 1 of pipe A
//! shows, which the plane goes over to at its next vertical blank (i915's
//! `skl_universal_plane.c`). The picture's size, format and place, the
//! display's power, clocks and links stay the firmware's.

use alloc::format;
use alloc::string::String;

use crate::ggtt::{self, PAGE};
use crate::info::{Pci, Screen};
use crate::regs::*;
use crate::Hardware;

/// What the firmware has plane 1 of pipe A show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// Its GGTT address.
    pub surface: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes a row.
    pub pitch: u32,
}

impl Shown {
    pub fn pages(&self) -> usize {
        (self.pitch as u64 * self.height as u64).div_ceil(PAGE) as usize
    }
}

/// What the screen shows, if it's the picture Genesis draws (`screen`) and
/// the display is set up plainly enough that a flip is all it takes to
/// show another. Reads only.
pub fn look(hw: &mut impl Hardware, pci: &Pci, screen: &Screen) -> Result<Shown, String> {
    let control = hw.read(PLANE_A_CONTROL);
    if control == u32::MAX || control & PLANE_ENABLE == 0 {
        return Err(format!("the screen isn't on pipe A's plane 1 (its control reads {control:#x})"));
    }
    let plain = control & (PLANE_FORMAT | PLANE_DECOMPRESSION | PLANE_TILING | PLANE_ASYNC_FLIP | PLANE_ROTATION) == PLANE_FORMAT_XRGB_8888;
    if !plain {
        return Err(format!("the plane shows something other than plain rows of 32-bit pixels (its control reads {control:#x})"));
    }
    let size = hw.read(PLANE_A_SIZE);
    let (width, height) = ((size & 0xFFFF) + 1, (size >> 16) + 1);
    let (pitch, offset) = ((hw.read(PLANE_A_STRIDE) & 0xFFF) * 64, hw.read(PLANE_A_OFFSET));
    if (width, height, pitch, offset) != (screen.width, screen.height, screen.pitch, 0) {
        return Err(format!(
            "the plane shows {width} x {height} pixels, {pitch} bytes a row, from {offset:#x}; Genesis draws {} x {}, {} bytes a row",
            screen.width, screen.height, screen.pitch
        ));
    }
    for (register, what) in [
        (COMPRESSION_CONTROL, "the display compresses the picture (FBC)"),
        (PANEL_REFRESH_CONTROL, "the panel refreshes itself (PSR)"),
        (PANEL_REFRESH_2_CONTROL, "the panel refreshes itself (PSR2)"),
    ] {
        let value = hw.read(register);
        if value & 1 << 31 != 0 {
            return Err(format!("{what}: register {register:#x} reads {value:#x}"));
        }
    }
    let (surface, live) = (hw.read(PLANE_A_SURFACE), hw.read(PLANE_A_SURFACE_LIVE));
    if surface != live || surface % PAGE as u32 != 0 {
        return Err(format!("the plane is told to show {surface:#x} and shows {live:#x}"));
    }
    // Going back to it must show what the processor draws.
    let shown = Shown { surface, width, height, pitch };
    let entry = hw.read_ggtt(surface / PAGE as u32);
    let through_aperture = screen.address.checked_sub(pci.bar2) == Some(surface as u64);
    if !through_aperture && entry != ggtt::entry(screen.address) {
        return Err(format!("the plane shows GGTT {surface:#x} (its entry reads {entry:#x}), and Genesis draws at {:#x}", screen.address));
    }
    Ok(shown)
}

/// Shows the picture at GGTT address `surface` from the next vertical
/// blank on.
pub fn flip(hw: &mut impl Hardware, surface: u32) {
    hw.write(PLANE_A_SURFACE, surface);
    // (Read back, so the write has arrived.)
    hw.read(PLANE_A_SURFACE);
}

/// Whether that's what's on the screen now.
pub fn shows(hw: &mut impl Hardware, surface: u32) -> bool {
    hw.read(PLANE_A_SURFACE_LIVE) & !0xFFF == surface
}

/// How many pictures the display has shown (it wraps round).
pub fn frames(hw: &mut impl Hardware) -> u32 {
    hw.read(PIPE_A_FRAMES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;

    #[test]
    fn knows_what_it_can_flip() {
        let mut sim = Sim::new();
        let (pci, screen) = (sim.pci(), sim.screen());
        let shown = look(&mut sim, &pci, &screen).unwrap();
        assert_eq!(shown, Shown { surface: 0, width: 1920, height: 1080, pitch: 7680 });
        assert_eq!(shown.pages(), 2025);
        // Drawn in stolen memory itself, not through the aperture.
        let direct = Screen { address: pci.bdsm, ..screen };
        assert_eq!(look(&mut sim, &pci, &direct), Ok(shown));
        // Anything else is left alone.
        assert!(look(&mut sim, &pci, &Screen { address: pci.bdsm + PAGE, ..screen }).unwrap_err().contains("Genesis draws at"));
        assert!(look(&mut sim, &pci, &Screen { width: 1280, ..screen }).unwrap_err().contains("1920 x 1080"));
        for (register, bits, why) in [
            (PLANE_A_CONTROL, PLANE_ENABLE, "isn't on pipe A"),
            (PLANE_A_CONTROL, 1 << 10, "other than plain rows"),
            (PLANE_A_CONTROL, PLANE_DECOMPRESSION, "other than plain rows"),
            (PLANE_A_CONTROL, 2 << 24, "other than plain rows"),
            (PLANE_A_OFFSET, 8, "from 0x8"),
            (COMPRESSION_CONTROL, 1 << 31, "FBC"),
            (PANEL_REFRESH_2_CONTROL, 1 << 31, "PSR2"),
            (PLANE_A_SURFACE_LIVE, 0x1000, "shows 0x1000"),
        ] {
            let mut sim = Sim::new();
            sim.change(register, bits);
            let why_not = look(&mut sim, &pci, &screen).unwrap_err();
            assert!(why_not.contains(why), "{why_not}");
        }
    }
}
