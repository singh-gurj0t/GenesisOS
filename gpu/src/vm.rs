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
//! invalidate them (see `Gt::forget`) before reusing the pages.
//!
//! Where nothing is bound, the entries lead to a scratch page of the
//! space's own, as i915's do: engines read ahead of what they were told to,
//! past the end of a batch or a buffer, and must find memory there. (It
//! can be written to as well: Gen12 can't tell a write to a read-only page
//! from a fault it can't get past, says i915.)

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::Hardware;
use crate::ggtt::PAGE;
use crate::ppgtt;

/// Addresses have 48 bits.
pub const TOP: u64 = 1 << 48;
/// Nothing is ever bound at the last page.
pub const NEVER_BOUND: u64 = TOP - PAGE;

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
    /// What entries say where nothing is bound, by level: the top table's
    /// leads to an empty third-level table, ..., the last's to the scratch
    /// page.
    nothing: [u64; 4],
    /// The scratch page, and those empty tables.
    scratch: [u64; 4],
    /// Every table below the top: its physical address, and how many of its
    /// entries are in use.
    used: BTreeMap<u64, u32>,
    /// Tables left empty, which the GPU may still know of.
    gone: Vec<u64>,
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

/// A new table, every entry `value`.
fn table(hw: &mut impl Hardware, value: u64) -> Option<u64> {
    let table = hw.allocate(1)?;
    for n in 0..512 {
        hw.write_memory(table + n * 8, value as u32);
        hw.write_memory(table + n * 8 + 4, (value >> 32) as u32);
    }
    hw.flush(table, PAGE as usize);
    Some(table)
}

impl Vm {
    pub fn new(hw: &mut impl Hardware) -> Option<Vm> {
        // From the bottom: the scratch page, a table of entries for it, a
        // table of entries for that one, ...
        let page = hw.allocate(1)?;
        hw.flush(page, PAGE as usize);
        let mut scratch = [page, 0, 0, 0];
        let mut nothing = [0, 0, 0, ppgtt::page_entry(page, ppgtt::UNCACHED)];
        for n in 1..4 {
            let Some(made) = table(hw, nothing[4 - n]) else {
                scratch[..n].iter().for_each(|&page| hw.free(page, 1));
                return None;
            };
            scratch[n] = made;
            nothing[3 - n] = ppgtt::table_entry(made);
        }
        let Some(pml4) = table(hw, nothing[0]) else {
            scratch.iter().for_each(|&page| hw.free(page, 1));
            return None;
        };
        Some(Vm { pml4, nothing, scratch, used: BTreeMap::new(), gone: Vec::new() })
    }

    /// The tables walked for `address`, top first, making the missing ones
    /// if `make`. Returns where the entry for its page is.
    fn entry(&mut self, hw: &mut impl Hardware, address: u64, make: bool) -> Result<Option<u64>, Problem> {
        let indices = ppgtt::indices(address);
        let mut table = self.pml4;
        for (level, &index) in indices[..3].iter().enumerate() {
            let at = table + index as u64 * 8;
            let entry = read64(hw, at);
            if entry != self.nothing[level] {
                table = ppgtt::address_of(entry);
                continue;
            }
            if !make {
                return Ok(None);
            }
            let next = self::table(hw, self.nothing[level + 1]).ok_or(Problem::NoMemory)?;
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
        if address % PAGE != 0 || end > NEVER_BOUND {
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

    /// Unbinds `count` pages from `address`. Returns how many were bound.
    /// Once the engines have dropped their translations, the pages may go,
    /// and the tables left empty ([`Vm::give_back`]).
    pub fn unbind(&mut self, hw: &mut impl Hardware, address: u64, count: u64) -> u64 {
        let mut unbound = 0;
        for n in 0..count {
            let page = address + n * PAGE;
            let Ok(Some(at)) = self.entry(hw, page, false) else { continue };
            if read64(hw, at) == self.nothing[3] {
                continue;
            }
            write64(hw, at, self.nothing[3]);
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
                self.gone.push(table);
                // Its parent's entry.
                let parent = self.table_at(hw, page, level);
                write64(hw, parent + indices[level] as u64 * 8, self.nothing[level]);
                table = parent;
                if table == self.pml4 {
                    break;
                }
            }
        }
        unbound
    }

    /// Gives back the tables left empty; the engines must have dropped the
    /// translations they held.
    pub fn give_back(&mut self, hw: &mut impl Hardware) {
        for table in self.gone.drain(..) {
            hw.free(table, 1);
        }
    }

    /// The table at `level` (0: the top) on the way to `address`.
    fn table_at(&self, hw: &mut impl Hardware, address: u64, level: usize) -> u64 {
        let indices = ppgtt::indices(address);
        let mut table = self.pml4;
        for &index in &indices[..level] {
            table = ppgtt::address_of(read64(hw, table + index as u64 * 8));
        }
        table
    }

    /// Where GPU address `address` goes, as the GPU would walk it, if
    /// something is bound there.
    pub fn translate(&self, hw: &mut impl Hardware, address: u64) -> Option<u64> {
        let mut table = self.pml4;
        for (level, index) in ppgtt::indices(address).into_iter().enumerate() {
            let entry = read64(hw, table + index as u64 * 8);
            if entry == self.nothing[level] {
                return None;
            }
            table = ppgtt::address_of(entry);
            if level == 3 {
                return Some(table + address % PAGE);
            }
        }
        None
    }

    /// Gives back all its tables. Nothing may be running in it, and the
    /// engines must have dropped the translations they held.
    pub fn free(mut self, hw: &mut impl Hardware) {
        self.give_back(hw);
        for &table in self.used.keys() {
            hw.free(table, 1);
        }
        for page in self.scratch {
            hw.free(page, 1);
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
        // The tables go once told that no engine knows of them.
        assert_eq!(sim.ram.freed, 0);
        vm.give_back(&mut sim);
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
