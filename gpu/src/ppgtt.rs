//! A context's own page tables (PPGTT): four levels, 512 entries a table,
//! laid out as the processor's are. Engines' commands such as the
//! blitter's are given addresses in them. The context's image says where
//! the top table (PML4) is, by its physical address. i915's
//! `gt/gen8_ppgtt.c` and `gt/intel_gtt.h`.

pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
const ADDRESS: u64 = 0x3FFF_FFFF_F000;

/// The cache setting an entry picks is one of eight (Gen12's PAT, set in
/// `regs::pat_index`): the index's bits go in bits 3, 4 and 7.
pub fn page_entry(address: u64, pat: u32) -> u64 {
    let mut entry = address & ADDRESS | PRESENT | WRITABLE;
    if pat & 1 != 0 {
        entry |= 1 << 3;
    }
    if pat & 2 != 0 {
        entry |= 1 << 4;
    }
    if pat & 4 != 0 {
        entry |= 1 << 7;
    }
    entry
}

/// The cache setting a page's entry picks.
pub fn pat_of(entry: u64) -> u32 {
    (entry >> 3 & 0b11 | entry >> 5 & 0b100) as u32
}

/// The page or table an entry points at.
pub fn address_of(entry: u64) -> u64 {
    entry & ADDRESS
}

/// An entry pointing at the next level's table.
pub fn table_entry(address: u64) -> u64 {
    address & ADDRESS | PRESENT | WRITABLE
}

/// The PAT as i915 sets it for Tiger Lake and Alder Lake: write-back,
/// write-combining, write-through, uncached, then write-back.
pub const PAT: [u32; 8] = {
    use crate::regs::{PAT_UC, PAT_WB, PAT_WC, PAT_WT};
    [PAT_WB, PAT_WC, PAT_WT, PAT_UC, PAT_WB, PAT_WB, PAT_WB, PAT_WB]
};
/// The index of the write-back setting in [`PAT`]: the GPU and the
/// processor share the last-level cache, so each sees what the other wrote.
pub const WRITE_BACK: u32 = 0;
/// The index of the uncached setting in [`PAT`].
pub const UNCACHED: u32 = 3;

/// Which entry each level uses for GPU address `address`: PML4, PDP, PD, PT.
pub fn indices(address: u64) -> [usize; 4] {
    [39, 30, 21, 12].map(|shift| (address >> shift) as usize & 511)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries() {
        // Uncached (index 3): bits 3 and 4, as i915's gen12_pte_encode.
        assert_eq!(page_entry(0x8000_0000, UNCACHED), 0x8000_001B);
        assert_eq!(page_entry(0x8000_0000, 0), 0x8000_0003);
        assert_eq!(page_entry(0x8000_0000, 4), 0x8000_0083);
        for pat in 0..8 {
            assert_eq!(pat_of(page_entry(0xFFFF_F000, pat)), pat);
        }
        assert_eq!(table_entry(0x1234_5000), 0x1234_5003);
        assert_eq!(indices(0x10_0000), [0, 0, 0, 256]);
        assert_eq!(indices(5 << 39 | 7 << 30 | 9 << 21 | 11 << 12 | 0x123), [5, 7, 9, 11]);
    }
}
