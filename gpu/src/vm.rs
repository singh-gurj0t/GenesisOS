//! A GPU address space of its own for one program (a PPGTT): its buffers
//! bound at the addresses it picks, as Linux's xe driver's VM_BIND does, the
//! page tables made as they're needed and given back once empty. A context
//! running in it reaches these pages and nothing else, which is what keeps
//! programs on the GPU apart.
//!
//! The tables are ordinary memory the GPU reads (four levels, 512 entries
//! each, see [`ppgtt`]); every entry written is flushed from the processor's
//! caches so the GPU sees it. After an unbind the GPU may still hold the old
//! translations in its TLB, so whoever runs work in this space must
//! invalidate them (MI_FLUSH_DW with its TLB bit) before reusing the pages.

use alloc::collections::BTreeMap;

use crate::Hardware;
use crate::ggtt::PAGE;
use crate::ppgtt::{self, PRESENT};

/// Addresses have 48 bits.
pub const TOP: u64 = 1 << 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Not a page boundary, or past the top.
    BadAddress,
    /// Something is bound there already.
    Taken(u64),
    /// No memory for a table.
    NoMemory,
}

pub struct Vm {
    /// The top table's physical address, for a context's image.
    pub pml4: u64,
    /// Every table below the top: its physical address, and how many of its
    /// entries are in use.
    used: BTreeMap<u64, u32>,
}

fn read64(hw: &mut impl Hardware, address: u64) -> u64 {
    hw.flush(address, 8);
    hw.read_memory(address) as u64 | (hw.read_memory(address + 4) as u64) << 32
}

fn write64(hw: &mut impl Hardware, address: u64, value: u64) {
    hw.write_memory(address, value as u32);
    hw.write_memory(address + 4, (value >> 32) as u32);
    hw.flush(address, 8);
}

impl Vm {
    pub fn new(hw: &mut impl Hardware) -> Option<Vm> {
        let pml4 = hw.allocate(1)?;
        hw.flush(pml4, PAGE as usize);
        Some(Vm { pml4, used: BTreeMap::new() })
    }

    /// The tables walked for `address`, top first, making the missing ones
    /// if `make`. Returns where the entry for its page is.
    fn entry(&mut self, hw: &mut impl Hardware, address: u64, make: bool) -> Result<Option<u64>, Problem> {
        let indices = ppgtt::indices(address);
        let mut table = self.pml4;
        for &index in &indices[..3] {
            let at = table + index as u64 * 8;
            let entry = read64(hw, at);
            if entry & PRESENT != 0 {
                table = entry & !0xFFF & 0x3FFF_FFFF_FFFF;
                continue;
            }
            if !make {
                return Ok(None);
            }
            let next = hw.allocate(1).ok_or(Problem::NoMemory)?;
            hw.flush(next, PAGE as usize);
            write64(hw, at, ppgtt::table_entry(next));
            if table != self.pml4 {
                *self.used.entry(table).or_insert(0) += 1;
            }
            self.used.insert(next, 0);
            table = next;
        }
        Ok(Some(table + indices[3] as u64 * 8))
    }

    /// Binds `pages` (physical addresses) at GPU address `address`, one after
    /// another, with cache setting `pat`. Nothing is bound if any page is
    /// taken.
    pub fn bind(&mut self, hw: &mut impl Hardware, address: u64, pages: &[u64], pat: u32) -> Result<(), Problem> {
        let end = address.checked_add(pages.len() as u64 * PAGE).ok_or(Problem::BadAddress)?;
        if address % PAGE != 0 || end > TOP {
            return Err(Problem::BadAddress);
        }
        for n in 0..pages.len() as u64 {
            if self.translate(hw, address + n * PAGE).is_some() {
                return Err(Problem::Taken(address + n * PAGE));
            }
        }
        for (n, &page) in pages.iter().enumerate() {
            let at = self.entry(hw, address + n as u64 * PAGE, true)?.ok_or(Problem::NoMemory)?;
            write64(hw, at, ppgtt::page_entry(page, pat));
            *self.used.get_mut(&(at & !0xFFF)).expect("a table the walk made") += 1;
        }
        Ok(())
    }

    /// Unbinds `count` pages from `address`, and gives back the tables left
    /// empty. Returns how many were bound.
    pub fn unbind(&mut self, hw: &mut impl Hardware, address: u64, count: u64) -> u64 {
        let mut unbound = 0;
        for n in 0..count {
            let page = address + n * PAGE;
            let Ok(Some(at)) = self.entry(hw, page, false) else { continue };
            if read64(hw, at) & PRESENT == 0 {
                continue;
            }
            write64(hw, at, 0);
            unbound += 1;
            // Empty tables go, from the bottom up, each emptying its parent.
            let mut table = at & !0xFFF;
            let indices = ppgtt::indices(page);
            for level in (0..3).rev() {
                let left = self.used.get_mut(&table).expect("a table of this space");
                *left -= 1;
                if *left > 0 {
                    break;
                }
                self.used.remove(&table);
                hw.free(table, 1);
                // Its parent's entry.
                let parent = self.table_at(hw, page, level);
                write64(hw, parent + indices[level] as u64 * 8, 0);
                table = parent;
                if table == self.pml4 {
                    break;
                }
            }
        }
        unbound
    }

    /// The table at `level` (0: the top) on the way to `address`.
    fn table_at(&self, hw: &mut impl Hardware, address: u64, level: usize) -> u64 {
        let indices = ppgtt::indices(address);
        let mut table = self.pml4;
        for &index in &indices[..level] {
            table = read64(hw, table + index as u64 * 8) & !0xFFF & 0x3FFF_FFFF_FFFF;
        }
        table
    }

    /// Where GPU address `address` goes, as the GPU would walk it.
    pub fn translate(&self, hw: &mut impl Hardware, address: u64) -> Option<u64> {
        let mut table = self.pml4;
        for (level, index) in ppgtt::indices(address).into_iter().enumerate() {
            let entry = read64(hw, table + index as u64 * 8);
            if entry & PRESENT == 0 {
                return None;
            }
            table = entry & !0xFFF & 0x3FFF_FFFF_FFFF;
            if level == 3 {
                return Some(table + address % PAGE);
            }
        }
        None
    }

    /// Gives back all its tables (nothing may be running in it).
    pub fn free(self, hw: &mut impl Hardware) {
        for &table in self.used.keys() {
            hw.free(table, 1);
        }
        hw.free(self.pml4, 1);
    }

    /// How many tables it has below the top.
    pub fn tables(&self) -> usize {
        self.used.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;

    #[test]
    fn binds_and_gives_tables_back() {
        let mut sim = Sim::new();
        let mut vm = Vm::new(&mut sim).unwrap();
        let pages = [0x9000_0000, 0x9000_5000, 0x9000_3000];
        vm.bind(&mut sim, 0x7F_FFFF_E000, &pages, ppgtt::UNCACHED).unwrap();
        // Two pages in one table, the third across a 512 GiB boundary: its
        // own PDP, PD and PT.
        assert_eq!(vm.translate(&mut sim, 0x7F_FFFF_E123), Some(0x9000_0123));
        assert_eq!(vm.translate(&mut sim, 0x7F_FFFF_F000), Some(0x9000_5000));
        assert_eq!(vm.translate(&mut sim, 0x80_0000_0000), Some(0x9000_3000));
        assert_eq!(vm.tables(), 6);
        assert_eq!(vm.bind(&mut sim, 0x7F_FFFF_F000, &[0x1000], 0), Err(Problem::Taken(0x7F_FFFF_F000)));
        assert_eq!(vm.bind(&mut sim, 0x123, &[0x1000], 0), Err(Problem::BadAddress));
        assert_eq!(vm.bind(&mut sim, TOP - PAGE, &[0x1000, 0x2000], 0), Err(Problem::BadAddress));
        assert!(sim.ram.errors.is_empty(), "{:?}", sim.ram.errors);
        // The GPU walks them the same way.
        assert_eq!(sim.walk(vm.pml4, 0x80_0000_0008), Some((0x9000_3008, ppgtt::UNCACHED)));
        assert_eq!(vm.unbind(&mut sim, 0x80_0000_0000, 1), 1);
        assert_eq!(vm.translate(&mut sim, 0x80_0000_0000), None);
        assert_eq!(vm.tables(), 3);
        assert_eq!(vm.unbind(&mut sim, 0x7F_FFFF_E000, 2), 2);
        assert_eq!(vm.tables(), 0);
        assert_eq!(sim.ram.freed, 6);
        // Nothing left in the top table.
        assert_eq!(sim.walk(vm.pml4, 0x7F_FFFF_E000), None);
    }

    #[test]
    fn programs_stay_apart() {
        let mut sim = Sim::new();
        let mut first = Vm::new(&mut sim).unwrap();
        let mut second = Vm::new(&mut sim).unwrap();
        // The same GPU address in each, different pages.
        first.bind(&mut sim, 0x10_0000, &[0xA000_0000], ppgtt::UNCACHED).unwrap();
        second.bind(&mut sim, 0x10_0000, &[0xB000_0000], ppgtt::UNCACHED).unwrap();
        assert_eq!(sim.walk(first.pml4, 0x10_0010), Some((0xA000_0010, ppgtt::UNCACHED)));
        assert_eq!(sim.walk(second.pml4, 0x10_0010), Some((0xB000_0010, ppgtt::UNCACHED)));
        // Neither reaches what only the other has.
        second.bind(&mut sim, 0x20_0000, &[0xC000_0000], ppgtt::UNCACHED).unwrap();
        assert_eq!(sim.walk(first.pml4, 0x20_0000), None);
    }
}
