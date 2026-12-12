//! Reading an Intel Wi-Fi firmware file (`.ucode`). After a header (a zero
//! word, the magic "IWL\n", 64 bytes saying which release it is, and two
//! version words), it's a list of TLVs: a type, a length, and that many
//! bytes, padded to a whole word. Most say what the firmware can do; the
//! "sections" are what gets loaded into the card: each begins with the
//! address in the card it goes to.
//!
//! Cards since Intel's 9000 series have two processors: the "LMAC" keeps
//! the radio's timing, the "UMAC" does the rest. An image's sections are
//! the LMAC's code, a marker, the UMAC's code, another marker, then code
//! that's "paged": it stays in the computer's memory and the card fetches
//! pieces as it needs them. Each part begins with a signature block (1656
//! bytes, Intel's "CSS" header) that the card checks before it runs any of
//! it, so a card only ever runs firmware Intel signed.
//!
//! Newer cards (the AX210 and later, the AX211 among them) start from a
//! small loader, the "IML", which the driver hands the card along with
//! where in memory the sections are.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

const MAGIC: u32 = 0x0A4C_5749;
const HEADER: usize = 88;

// TLV types.
const SECTION_RUNTIME: u32 = 19;
const SECTION_INIT: u32 = 20;
const SECTION_WOWLAN: u32 = 21;
const SECURE_SECTION_RUNTIME: u32 = 24;
const SECURE_SECTION_INIT: u32 = 25;
const SECURE_SECTION_WOWLAN: u32 = 26;
const CAPABILITIES: u32 = 30;
const VERSION: u32 = 36;
const IML: u32 = 52;

/// Capabilities (bit numbers, as the file lists them).
/// The radio settings may be given in pieces, not in one block.
pub const FRAGMENTED_PNVM: u32 = 32;

/// The "addresses" of the markers between an image's parts.
const LMAC_UMAC_MARKER: u32 = 0xFFFF_CCCC;
const PAGING_MARKER: u32 = 0xAAAA_BBBB;

/// Which firmware image a section belongs to: the one that runs normally,
/// the one that calibrates the radio first (older cards), or the one for
/// waking on wireless.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Image {
    Runtime,
    Init,
    Wowlan,
}

/// Which part of an image a section is in (see the module's notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Lmac,
    Umac,
    Paging,
}

/// A piece to load into the card: where, and what.
#[derive(Debug)]
pub struct Section<'a> {
    pub image: Image,
    pub part: Part,
    pub address: u32,
    pub data: &'a [u8],
}

/// The firmware's version, as Linux shows it: "89.a67023b2.0".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub local: u8,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{:08x}.{}", self.major, self.minor, self.local)
    }
}

#[derive(Debug)]
pub struct Firmware<'a> {
    /// Which release it is, in words.
    pub description: String,
    /// Its version, when the file says.
    pub version: Option<Version>,
    pub sections: Vec<Section<'a>>,
    /// The loader the card starts from, on cards that have one.
    pub iml: Option<&'a [u8]>,
    /// What it can do, as (which group of 32, bits).
    pub capabilities: Vec<(u32, u32)>,
    /// How many TLVs it has in all.
    pub entries: usize,
}

impl Firmware<'_> {
    /// How many bytes go into the card for `image`.
    pub fn size(&self, image: Image) -> usize {
        self.sections.iter().filter(|s| s.image == image).map(|s| s.data.len()).sum()
    }

    pub fn has_capability(&self, bit: u32) -> bool {
        self.capabilities.iter().any(|&(group, bits)| group == bit / 32 && bits & (1 << (bit % 32)) != 0)
    }

    /// How many bytes, and sections, `part` of `image` has.
    pub fn part(&self, image: Image, part: Part) -> (usize, usize) {
        let sections = self.sections.iter().filter(|s| s.image == image && s.part == part);
        sections.fold((0, 0), |(bytes, count), s| (bytes + s.data.len(), count + 1))
    }
}

pub fn parse(file: &[u8]) -> Result<Firmware<'_>, &'static str> {
    let word = |at: usize| file.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if file.len() < HEADER || word(0) != Some(0) || word(4) != Some(MAGIC) {
        return Err("it isn't an Intel Wi-Fi firmware file");
    }
    let text = &file[8..72];
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    let description = String::from_utf8_lossy(&text[..end]).trim().into();
    let mut firmware = Firmware { description, version: None, sections: Vec::new(), iml: None, capabilities: Vec::new(), entries: 0 };
    // Which part each image's sections are up to.
    let mut parts = [Part::Lmac; 3];
    let mut at = HEADER;
    while at + 8 <= file.len() {
        let (kind, length) = (word(at).unwrap(), word(at + 4).unwrap() as usize);
        let data = file.get(at + 8..at + 8 + length).ok_or("an entry runs past the end of the file")?;
        firmware.entries += 1;
        let image = match kind {
            SECTION_RUNTIME | SECURE_SECTION_RUNTIME => Some(Image::Runtime),
            SECTION_INIT | SECURE_SECTION_INIT => Some(Image::Init),
            SECTION_WOWLAN | SECURE_SECTION_WOWLAN => Some(Image::Wowlan),
            _ => None,
        };
        if let Some(image) = image {
            if data.len() < 4 {
                return Err("a section is too short to say where it goes");
            }
            let address = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
            let part = &mut parts[image as usize];
            match address {
                LMAC_UMAC_MARKER => *part = Part::Umac,
                PAGING_MARKER => *part = Part::Paging,
                _ => firmware.sections.push(Section { image, part: *part, address, data: &data[4..] }),
            }
        } else if kind == VERSION && data.len() >= 9 {
            let value = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            firmware.version = Some(Version { major: value(0), minor: value(4), local: data[8] });
        } else if kind == IML {
            firmware.iml = Some(data);
        } else if kind == CAPABILITIES && data.len() >= 8 {
            let value = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            firmware.capabilities.push((value(0), value(4)));
        }
        // Padded to a whole word.
        at += 8 + length.div_ceil(4) * 4;
    }
    if firmware.sections.is_empty() {
        return Err("it has nothing to load into the card");
    }
    Ok(firmware)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn entry(file: &mut Vec<u8>, kind: u32, data: &[u8]) {
        file.extend(kind.to_le_bytes());
        file.extend((data.len() as u32).to_le_bytes());
        file.extend(data);
        while file.len() % 4 != 0 {
            file.push(0);
        }
    }

    /// A file downloaded from linux-firmware into the project's firmware
    /// folder, if it's there.
    pub(crate) fn downloaded(name: &str) -> Option<Vec<u8>> {
        std::fs::read(std::format!("{}/../firmware/iwlwifi/{name}", env!("CARGO_MANIFEST_DIR"))).ok()
    }

    #[test]
    fn reads_a_file() {
        let mut file = Vec::new();
        file.extend(0u32.to_le_bytes());
        file.extend(MAGIC.to_le_bytes());
        let mut text = [0u8; 64];
        text[..19].copy_from_slice(b"release/core89::v1 ");
        file.extend(text);
        file.extend([0u8; 16]);
        // Something it can do (3 bytes, padded), its version, its loader,
        // two LMAC pieces, the marker, a UMAC piece, the other marker, a
        // paged piece, and an init one.
        entry(&mut file, 31, &[1, 2, 3]);
        entry(&mut file, VERSION, &[89, 0, 0, 0, 0xB2, 0x23, 0x70, 0xA6, 0, 0, 0, 0]);
        entry(&mut file, IML, &[9; 6]);
        entry(&mut file, SECTION_RUNTIME, &[0x00, 0x00, 0x40, 0x00, 0xAA, 0xBB, 0xCC, 0xDD]);
        entry(&mut file, SECTION_RUNTIME, &[0x00, 0x10, 0x40, 0x00, 0xEE]);
        entry(&mut file, SECTION_RUNTIME, &[0xCC, 0xCC, 0xFF, 0xFF, 0, 0, 0, 0]);
        entry(&mut file, SECTION_RUNTIME, &[0x00, 0x00, 0x44, 0x80, 1, 2, 3]);
        entry(&mut file, SECTION_RUNTIME, &[0xBB, 0xBB, 0xAA, 0xAA, 0, 0, 0, 0]);
        entry(&mut file, SECTION_RUNTIME, &[0x00, 0x00, 0x00, 0x01, 4, 5]);
        entry(&mut file, SECTION_INIT, &[0x00, 0x00, 0x80, 0x00, 1, 2]);
        let firmware = parse(&file).unwrap();
        assert_eq!(firmware.description, "release/core89::v1");
        assert_eq!(firmware.version.unwrap().to_string(), "89.a67023b2.0");
        assert_eq!(firmware.iml, Some(&[9u8; 6][..]));
        assert!(!firmware.has_capability(FRAGMENTED_PNVM));
        assert_eq!(firmware.entries, 10);
        // The markers aren't sections.
        assert_eq!(firmware.sections.len(), 5);
        assert_eq!((firmware.sections[0].address, firmware.sections[0].data), (0x0040_0000, &[0xAA, 0xBB, 0xCC, 0xDD][..]));
        assert_eq!(firmware.sections[1].address, 0x0040_1000);
        assert_eq!(firmware.part(Image::Runtime, Part::Lmac), (5, 2));
        assert_eq!(firmware.part(Image::Runtime, Part::Umac), (3, 1));
        assert_eq!(firmware.part(Image::Runtime, Part::Paging), (2, 1));
        // The init image's parts are counted on their own.
        assert_eq!(firmware.part(Image::Init, Part::Lmac), (2, 1));
        assert_eq!((firmware.size(Image::Runtime), firmware.size(Image::Init), firmware.size(Image::Wowlan)), (10, 2, 0));
        // Cut short, or not firmware at all.
        assert!(parse(&file[..file.len() - 3]).is_err());
        assert!(parse(b"MZ not firmware").is_err());
        let mut no_sections = file[..HEADER].to_vec();
        entry(&mut no_sections, 30, &[1]);
        assert!(parse(&no_sections).is_err());
    }

    /// The AX211's real firmware, when it's been downloaded (see
    /// firmware\README.md); skipped otherwise.
    #[test]
    fn reads_the_ax211_firmware() {
        let Some(file) = downloaded("iwlwifi-so-a0-gf-a0-89.ucode") else { return };
        let firmware = parse(&file).unwrap();
        assert!(firmware.description.starts_with("release/"), "{}", firmware.description);
        assert_eq!(firmware.version.unwrap().major, 89);
        assert_eq!(firmware.version.unwrap().to_string(), "89.a67023b2.0");
        // One image, in three parts, each starting with its signature
        // block; and the loader.
        assert_eq!((firmware.size(Image::Init), firmware.size(Image::Wowlan)), (0, 0));
        assert_eq!(firmware.part(Image::Runtime, Part::Lmac).1, 15);
        assert_eq!(firmware.part(Image::Runtime, Part::Umac).1, 17);
        assert_eq!(firmware.part(Image::Runtime, Part::Paging).1, 26);
        for part in [Part::Lmac, Part::Umac, Part::Paging] {
            let first = firmware.sections.iter().find(|s| s.part == part).unwrap();
            assert_eq!(first.data.len(), 1656);
        }
        assert!(firmware.iml.is_some_and(|iml| iml.len() > 4096));
        assert_eq!(firmware.capabilities.len(), 5);
        assert!(firmware.size(Image::Runtime) > 1_500_000);
    }
}
