//! What a battery's ACPI methods return, made sense of: `_BIF` or `_BIX`
//! (what the battery is: its capacity when new and when last full, its
//! model) and `_BST` (how it is now: charging or not, charge left, rate).

use alloc::string::String;

use crate::Value;

/// What firmware writes for "don't know".
const UNKNOWN: u64 = 0xFFFF_FFFF;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// Capacities in milliwatt-hours (else milliamp-hours).
    pub milliwatts: bool,
    pub design_capacity: Option<u64>,
    pub full_capacity: Option<u64>,
    pub design_voltage: Option<u64>,
    /// The firmware's own warning and low levels, in capacity units.
    pub warning: Option<u64>,
    pub low: Option<u64>,
    pub cycles: Option<u64>,
    pub model: String,
    pub serial: String,
    pub chemistry: String,
    pub maker: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub discharging: bool,
    pub charging: bool,
    /// The firmware says it's critically low.
    pub critical: bool,
    /// Milliwatts (or milliamps) flowing in or out.
    pub rate: Option<u64>,
    pub remaining: Option<u64>,
    /// Millivolts.
    pub voltage: Option<u64>,
}

fn known(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::integer).filter(|&v| v != UNKNOWN && v != u64::MAX)
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::text).map(|t| String::from(t.trim())).unwrap_or_default()
}

/// Reads `_BIX`'s package (`extended`) or `_BIF`'s.
pub fn info(value: &Value, extended: bool) -> Option<Info> {
    let items = value.package()?;
    // _BIX starts with its revision, and has cycle count and more in the middle.
    let at = |bif: usize, bix: usize| items.get(if extended { bix } else { bif });
    if items.len() < if extended { 20 } else { 13 } {
        return None;
    }
    Some(Info {
        milliwatts: at(0, 1).and_then(Value::integer) == Some(0),
        design_capacity: known(at(1, 2)),
        full_capacity: known(at(2, 3)).filter(|&v| v > 0),
        design_voltage: known(at(4, 5)),
        warning: known(at(5, 6)),
        low: known(at(6, 7)),
        cycles: if extended { known(items.get(8)) } else { None },
        model: text(at(9, 16)),
        serial: text(at(10, 17)),
        chemistry: text(at(11, 18)),
        maker: text(at(12, 19)),
    })
}

/// Reads `_BST`'s package.
pub fn status(value: &Value) -> Option<Status> {
    let items = value.package()?;
    if items.len() < 4 {
        return None;
    }
    let state = items[0].integer()?;
    Some(Status {
        discharging: state & 1 != 0,
        charging: state & 2 != 0,
        critical: state & 4 != 0,
        rate: known(items.get(1)),
        remaining: known(items.get(2)),
        voltage: known(items.get(3)),
    })
}

/// How full the battery is, from 0 to 100.
pub fn percent(info: &Info, status: &Status) -> Option<u8> {
    let full = info.full_capacity.or(info.design_capacity)?;
    let remaining = status.remaining?;
    if full == 0 {
        return None;
    }
    Some((remaining * 100 + full / 2).checked_div(full)?.min(100) as u8)
}

/// The size of a battery's current as its embedded controller holds it (in
/// mA, a 16-bit two's-complement number, negative while discharging), or
/// `None` if it reads as unknown (0xFFFF). Some firmware reports a rate in
/// `_BST` only when a switch is on that nothing turns on (HP's: its
/// `UPBS` gives the rate only `If (BRTM == 1)`, from `MCUR` through
/// `ATOW`); this is what that branch reads, so the OS can do it itself.
pub fn current_size(raw: u64) -> Option<u64> {
    let raw = raw & 0xFFFF;
    if raw == 0xFFFF {
        return None;
    }
    Some(if raw & 0x8000 != 0 { (!raw).wrapping_add(1) & 0xFFFF } else { raw })
}

/// Minutes until empty (discharging) or full (charging), if the rate is
/// known.
pub fn minutes_left(info: &Info, status: &Status) -> Option<u64> {
    let rate = status.rate.filter(|&r| r > 0)?;
    let remaining = status.remaining?;
    if status.discharging {
        Some(remaining * 60 / rate)
    } else if status.charging {
        let full = info.full_capacity.or(info.design_capacity)?;
        Some(full.saturating_sub(remaining) * 60 / rate)
    } else {
        None
    }
}

/// How fast the battery is being drained or charged, in milliwatts, if the
/// rate is known: as given (a battery that counts in mWh reports its rate
/// in mW), or for one that counts in mAh its current times its voltage
/// (mV).
pub fn milliwatts(info: &Info, status: &Status) -> Option<u64> {
    let rate = status.rate?;
    if info.milliwatts {
        Some(rate)
    } else {
        Some(rate * status.voltage.or(info.design_voltage)? / 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn s(text: &str) -> Value {
        Value::String(String::from(text))
    }

    #[test]
    fn reads_bix_and_bst() {
        let bix = Value::Package(vec![
            Value::Integer(1),
            Value::Integer(0),
            Value::Integer(52_500),
            Value::Integer(50_000),
            Value::Integer(1),
            Value::Integer(11_550),
            Value::Integer(5_000),
            Value::Integer(2_500),
            Value::Integer(37),
            Value::Integer(95_000),
            Value::Integer(25_000),
            Value::Integer(15_000),
            Value::Integer(35_000),
            Value::Integer(25_000),
            Value::Integer(100),
            Value::Integer(100),
            s("Primary"),
            s("SerialNumber"),
            s("LION"),
            s("HP"),
        ]);
        let info = info(&bix, true).unwrap();
        assert!(info.milliwatts);
        assert_eq!(info.full_capacity, Some(50_000));
        assert_eq!(info.cycles, Some(37));
        assert_eq!(info.chemistry, "LION");
        let bst = Value::Package(vec![Value::Integer(1), Value::Integer(10_000), Value::Integer(25_000), Value::Integer(11_800)]);
        let status = status(&bst).unwrap();
        assert!(status.discharging && !status.charging);
        assert_eq!(percent(&info, &status), Some(50));
        assert_eq!(minutes_left(&info, &status), Some(150));
        let charging = Status { discharging: false, charging: true, ..status };
        assert_eq!(minutes_left(&info, &charging), Some(150));
        // A battery counting in mWh gives its rate in mW; one counting in
        // mAh, its current (10 A at 11.8 V is 118 W).
        assert_eq!(milliwatts(&info, &status), Some(10_000));
        let amps = Info { milliwatts: false, ..info.clone() };
        assert_eq!(milliwatts(&amps, &status), Some(118_000));
        // No voltage now: its design voltage (11.55 V) instead.
        assert_eq!(milliwatts(&amps, &Status { voltage: None, ..status }), Some(115_500));
    }

    #[test]
    fn unknowns_stay_unknown() {
        let bst = Value::Package(vec![Value::Integer(2), Value::Integer(0xFFFF_FFFF), Value::Integer(100), Value::Integer(0xFFFF_FFFF)]);
        let status = status(&bst).unwrap();
        assert_eq!(status.rate, None);
        assert_eq!(status.voltage, None);
        let info = Info { full_capacity: Some(400), ..Info::default() };
        assert_eq!(percent(&info, &status), Some(25));
        assert_eq!(minutes_left(&info, &status), None);
    }

    #[test]
    fn current_as_the_controller_holds_it() {
        // Discharging at 1.5 A: negative, in two's complement.
        assert_eq!(current_size(0xFA24), Some(1500));
        // Charging at 2 A.
        assert_eq!(current_size(2000), Some(2000));
        assert_eq!(current_size(0), Some(0));
        // Unknown.
        assert_eq!(current_size(0xFFFF), None);
        // Only the low 16 bits count (as the firmware's own code masks).
        assert_eq!(current_size(0x1_FA24), Some(1500));
        assert_eq!(current_size(0x8000), Some(0x8000));
    }
}
