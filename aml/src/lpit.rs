//! The low-power idle table (LPIT, Intel's "ACPI Low Power Idle Table"):
//! the platform's low-power idle states, and for each a counter of the time
//! spent in it. On Intel laptops there are two: the processor package's
//! deepest idle (PC10, counted by an MSR) and the platform's own (S0ix: the
//! chipset's SLP_S0 signal, counted in its power controller's memory).
//! Reading them before and after sleeping shows whether the sleep reached
//! them, and for how much of the time (Linux's `drivers/acpi/acpi_lpit.c`).

use alloc::vec::Vec;

/// Where a counter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counter {
    /// A model-specific register.
    Msr(u32),
    /// Memory, `bits` wide.
    Memory { address: u64, bits: u8 },
}

/// One state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub id: u16,
    pub counter: Counter,
    /// The counter's rate (per second); 0 means the processor's time-stamp
    /// counter's.
    pub frequency: u64,
}

/// The states whose counters can be read: enabled, the counter available,
/// and in memory or an MSR. `table` is the whole LPIT.
pub fn states(table: &[u8]) -> Vec<State> {
    let mut states = Vec::new();
    let mut at = 36;
    while at + 56 <= table.len() {
        let word = |offset: usize| u32::from_le_bytes(table[at + offset..at + offset + 4].try_into().unwrap());
        let (kind, length) = (word(0), word(4) as usize);
        if length < 8 {
            break;
        }
        // Type 0 (a native C-state); flags: bit 0 disabled, bit 1 no counter.
        if kind == 0 && length >= 56 && word(12) & 3 == 0 {
            let space = table[at + 36];
            let bits = table[at + 37];
            let address = u64::from_le_bytes(table[at + 40..at + 48].try_into().unwrap());
            let counter = match space {
                0 if address != 0 => Some(Counter::Memory { address, bits: if bits == 0 { 32 } else { bits } }),
                0x7F => Some(Counter::Msr(address as u32)),
                _ => None,
            };
            if let Some(counter) = counter {
                let id = u16::from_le_bytes([table[at + 8], table[at + 9]]);
                let frequency = u64::from_le_bytes(table[at + 48..at + 56].try_into().unwrap());
                states.push(State { id, counter, frequency });
            }
        }
        at += length;
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(id: u16, flags: u32, space: u8, bits: u8, address: u64, frequency: u64) -> Vec<u8> {
        let mut d = alloc::vec![0u8; 56];
        d[4..8].copy_from_slice(&56u32.to_le_bytes());
        d[8..10].copy_from_slice(&id.to_le_bytes());
        d[12..16].copy_from_slice(&flags.to_le_bytes());
        d[36] = space;
        d[37] = bits;
        d[40..48].copy_from_slice(&address.to_le_bytes());
        d[48..56].copy_from_slice(&frequency.to_le_bytes());
        d
    }

    #[test]
    fn reads_the_states() {
        // As Intel laptops have them: PC10's MSR (0x632, the TSC's rate),
        // the chipset's SLP_S0 counter in memory (10 kHz here); and a
        // disabled one.
        let mut table = alloc::vec![0u8; 36];
        table.extend(descriptor(0, 0, 0x7F, 64, 0x632, 0));
        table.extend(descriptor(1, 0, 0, 32, 0xFE00_193C, 10_000));
        table.extend(descriptor(2, 1, 0x7F, 64, 0x633, 0));
        let states = states(&table);
        assert_eq!(states, [
            State { id: 0, counter: Counter::Msr(0x632), frequency: 0 },
            State { id: 1, counter: Counter::Memory { address: 0xFE00_193C, bits: 32 }, frequency: 10_000 },
        ]);
        assert!(super::states(&table[..40]).is_empty());
    }
}
