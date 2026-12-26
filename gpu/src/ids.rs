//! Which Intel graphics chip a PCI device ID is. The lists are i915's
//! (`include/drm/intel/pciids.h`); Genesis's driver knows Gen12's Xe-LP
//! chips, which share their registers, forcewake table and context layout.

/// What the PCI ID says about a chip the driver knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// The processor family, as Intel names it.
    pub name: &'static str,
    /// Its graphics version (12.0 for all of these: Xe-LP).
    pub graphics: (u8, u8),
    /// Its display engine's version.
    pub display: u8,
    /// The video decode engines it can have (bit n: VCS n), before fuses.
    pub video: u8,
    /// The video enhancement engines it can have (bit n: VECS n).
    pub video_enhance: u8,
}

const fn platform(name: &'static str, display: u8, video: u8) -> Platform {
    Platform { name, graphics: (12, 0), display, video, video_enhance: 1 }
}

const TIGER_LAKE: Platform = platform("Tiger Lake", 12, 0b101);
const ROCKET_LAKE: Platform = platform("Rocket Lake", 12, 0b101);
const ALDER_LAKE_S: Platform = platform("Alder Lake-S", 12, 0b101);
const ALDER_LAKE_P: Platform = platform("Alder Lake-P", 13, 0b101);
const ALDER_LAKE_N: Platform = platform("Alder Lake-N", 13, 0b001);
const RAPTOR_LAKE_S: Platform = platform("Raptor Lake-S", 12, 0b101);
const RAPTOR_LAKE_P: Platform = platform("Raptor Lake-P", 13, 0b101);
const RAPTOR_LAKE_U: Platform = platform("Raptor Lake-U", 13, 0b101);

/// The chip with PCI device ID `device` (vendor 8086), if the driver knows
/// it.
pub fn lookup(device: u16) -> Option<Platform> {
    Some(match device {
        0x9A40 | 0x9A49 | 0x9A59 | 0x9A60 | 0x9A68 | 0x9A70 | 0x9A78 | 0x9AC0 | 0x9AC9 | 0x9AD9 | 0x9AF8 => TIGER_LAKE,
        0x4C80 | 0x4C8A | 0x4C8B | 0x4C8C | 0x4C90 | 0x4C9A => ROCKET_LAKE,
        0x4680 | 0x4682 | 0x4688 | 0x468A | 0x468B | 0x4690 | 0x4692 | 0x4693 => ALDER_LAKE_S,
        0x46A0 | 0x46A1 | 0x46A2 | 0x46A3 | 0x46A6 | 0x46A8 | 0x46AA | 0x462A | 0x4626 | 0x4628 | 0x46B0 | 0x46B1 | 0x46B2 | 0x46B3 | 0x46C0 | 0x46C1
        | 0x46C2 | 0x46C3 => ALDER_LAKE_P,
        0x46D0 | 0x46D1 | 0x46D2 | 0x46D3 | 0x46D4 => ALDER_LAKE_N,
        0xA780 | 0xA781 | 0xA782 | 0xA783 | 0xA788 | 0xA789 | 0xA78A | 0xA78B => RAPTOR_LAKE_S,
        0xA720 | 0xA7A0 | 0xA7A8 | 0xA7AA | 0xA7AB => RAPTOR_LAKE_P,
        0xA721 | 0xA7A1 | 0xA7A9 | 0xA7AC | 0xA7AD => RAPTOR_LAKE_U,
        _ => return None,
    })
}

/// What Intel calls a chip's graphics by its EU count (Xe-LP: 96 EUs is
/// "Iris Xe", fewer "UHD Graphics").
pub fn marketing_name(eus: u32) -> &'static str {
    if eus >= 80 { "Intel Iris Xe Graphics" } else { "Intel UHD Graphics" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_victus() {
        let chip = lookup(0x46A3).unwrap();
        assert_eq!(chip.name, "Alder Lake-P");
        assert_eq!((chip.graphics, chip.display), ((12, 0), 13));
        assert_eq!(lookup(0x1234), None);
        // The NVIDIA card's numbers mean nothing here.
        assert_eq!(lookup(0x25A2), None);
    }
}
