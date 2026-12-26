//! An NVMe drive's autonomous power state transitions (APST), as Linux's
//! `nvme_configure_apst` (drivers/nvme/host/core.c) sets them up.
//!
//! The drive lists its power states in its Identify Controller data
//! (bytes 2048 on, 32 each): the most power each draws, whether it's
//! "non-operational" (the drive does nothing in it, and leaves it by itself
//! when a command comes), and how long it takes to enter and leave. With
//! APST, the drive drops into such a state by itself after a time idle,
//! given for each state by a table of 32 entries (8 bytes each: the state
//! to go to, bits 3-7, and the idle time in milliseconds, bits 8-31).
//!
//! Linux's rules: only non-operational states whose exit takes at most
//! 100 ms (its default most latency); a state whose entry and exit
//! together take at most 15 ms is gone to after 100 ms idle, one taking
//! at most 100 ms after 2 s. Of the states of each kind only the deepest
//! is used (states are looked at from the deepest up), and each state's
//! entry points at the next deeper one used.

/// Identify Controller's fields this uses.
const NPSS: usize = 263;
const APSTA: usize = 265;
const STATES: usize = 2048;

/// Linux's defaults (its module parameters).
const MOST_LATENCY_US: u64 = 100_000;
const PRIMARY_TIMEOUT_MS: u64 = 100;
const PRIMARY_LATENCY_US: u64 = 15_000;
const SECONDARY_TIMEOUT_MS: u64 = 2000;
const SECONDARY_LATENCY_US: u64 = 100_000;

/// One power state, as the drive describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerState {
    /// The most power it draws, in centiwatts (or tens of microwatts if
    /// `max_power_scale` says so).
    pub max_power: u16,
    pub max_power_scale: bool,
    pub non_operational: bool,
    pub entry_us: u32,
    pub exit_us: u32,
}

/// A drive's power states (at most 32).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct States {
    pub states: [Option<PowerState>; 32],
    /// How many it has (NPSS + 1).
    pub count: usize,
}

/// The drive's power states, if it does APST (`None` if it doesn't, or
/// says it has more than 32 states).
pub fn power_states(identify: &[u8]) -> Option<States> {
    if identify.len() < STATES + 32 * 32 || identify[APSTA] & 1 == 0 || identify[NPSS] > 31 {
        return None;
    }
    let count = identify[NPSS] as usize + 1;
    let mut states = States { states: [None; 32], count };
    for (i, slot) in states.states.iter_mut().take(count).enumerate() {
        let d = &identify[STATES + 32 * i..STATES + 32 * i + 32];
        let word = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
        *slot = Some(PowerState { max_power: u16::from_le_bytes([d[0], d[1]]), max_power_scale: d[3] & 1 != 0, non_operational: d[3] & 2 != 0, entry_us: word(4), exit_us: word(8) });
    }
    Some(states)
}

/// The APST table to send (Set Features, feature 0x0C, with the "enable"
/// bit), and the deepest state it lets the drive reach by itself with its
/// idle time (`None` if no state qualifies: the table is then all zeros).
pub fn table(states: &States) -> ([u8; 256], Option<(usize, u64)>) {
    let mut table = [0u8; 256];
    let mut target: u64 = 0;
    let mut deepest = None;
    // Which kind of timeout was last used (1 primary, 2 secondary): only
    // the deepest state of each kind is used.
    let mut last_kind = u32::MAX;
    for state in (0..states.count).rev() {
        if target != 0 {
            table[8 * state..8 * state + 8].copy_from_slice(&target.to_le_bytes());
        }
        let Some(s) = states.states[state] else { continue };
        if !s.non_operational || s.exit_us as u64 > MOST_LATENCY_US {
            continue;
        }
        let total = s.exit_us as u64 + s.entry_us as u64;
        let idle_ms = if total <= PRIMARY_LATENCY_US {
            if last_kind == 1 {
                continue;
            }
            last_kind = 1;
            PRIMARY_TIMEOUT_MS
        } else if total <= SECONDARY_LATENCY_US {
            if last_kind <= 2 {
                continue;
            }
            last_kind = 2;
            SECONDARY_TIMEOUT_MS
        } else {
            continue;
        };
        target = (state as u64) << 3 | idle_ms << 8;
        if deepest.is_none() {
            deepest = Some((state, idle_ms));
        }
    }
    (table, deepest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Identify data with these states: (max power, non-operational,
    /// entry µs, exit µs), and APST supported.
    fn identify(states: &[(u16, bool, u32, u32)]) -> std::vec::Vec<u8> {
        let mut data = std::vec![0u8; 4096];
        data[NPSS] = (states.len() - 1) as u8;
        data[APSTA] = 1;
        for (i, &(power, non_operational, entry, exit)) in states.iter().enumerate() {
            let at = STATES + 32 * i;
            data[at..at + 2].copy_from_slice(&power.to_le_bytes());
            data[at + 3] = if non_operational { 2 } else { 0 };
            data[at + 4..at + 8].copy_from_slice(&entry.to_le_bytes());
            data[at + 8..at + 12].copy_from_slice(&exit.to_le_bytes());
        }
        data
    }

    fn entry(table: &[u8; 256], state: usize) -> (u64, u64) {
        let value = u64::from_le_bytes(table[8 * state..8 * state + 8].try_into().unwrap());
        ((value >> 3) & 0x1F, value >> 8)
    }

    #[test]
    fn a_typical_drive() {
        // Three operational states, then PS3 (5 ms in, 5 ms out) and PS4
        // (5 ms in, 40 ms out), as many laptop drives have.
        let data = identify(&[(800, false, 0, 0), (600, false, 0, 0), (400, false, 0, 0), (5, true, 5000, 5000), (1, true, 5000, 40000)]);
        let states = power_states(&data).unwrap();
        assert_eq!(states.count, 5);
        let (entries, deepest) = table(&states);
        // PS0-PS3 go to PS3 after 100 ms (its round trip is 10 ms); PS3 goes
        // to PS4 after 2 s (45 ms); PS4 goes nowhere.
        for state in 0..3 {
            assert_eq!(entry(&entries, state), (3, 100));
        }
        assert_eq!(entry(&entries, 3), (4, 2000));
        assert_eq!(entry(&entries, 4), (0, 0));
        assert_eq!(deepest, Some((4, 2000)));
    }

    #[test]
    fn too_slow_or_unsupported() {
        // A deepest state taking 200 ms to leave is never used.
        let data = identify(&[(800, false, 0, 0), (5, true, 2000, 2000), (1, true, 10_000, 200_000)]);
        let (entries, deepest) = table(&power_states(&data).unwrap());
        assert_eq!((entry(&entries, 0), entry(&entries, 1), entry(&entries, 2)), ((1, 100), (0, 0), (0, 0)));
        assert_eq!(deepest, Some((1, 100)));
        // Two quick states: only the deeper is used, after 100 ms, from
        // both states above it.
        let data = identify(&[(800, false, 0, 0), (5, true, 1000, 1000), (3, true, 2000, 2000)]);
        let (entries, deepest) = table(&power_states(&data).unwrap());
        assert_eq!((entry(&entries, 0), entry(&entries, 1), entry(&entries, 2)), ((2, 100), (2, 100), (0, 0)));
        assert_eq!(deepest, Some((2, 100)));
        // No APST, or no non-operational state.
        let mut data = identify(&[(800, false, 0, 0)]);
        assert_eq!(table(&power_states(&data).unwrap()).1, None);
        data[APSTA] = 0;
        assert_eq!(power_states(&data), None);
    }
}
