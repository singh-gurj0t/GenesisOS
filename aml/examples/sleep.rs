//! What a PC's saved ACPI tables say about sleeping, run through Genesis's
//! AML interpreter with a pretend embedded controller: the sleep states it
//! has (`_S0_` to `_S5_`), its lid (`_LID`, and which embedded controller
//! events tell it), and its low-power S0 idle device (LPS0, PNP0D80: which
//! `_DSM` functions it has for Intel's and Microsoft's UUIDs).
//!
//!   cargo run -p genesis-aml --example sleep -- dsdt.aml [ssdt.aml ...]
//!
//! (On Windows, the tables are in the registry, under
//! HKEY_LOCAL_MACHINE\HARDWARE\ACPI.) `--lid=0` starts the embedded
//! controller's bytes as zeros (the default), `--ec=file` from a file.

use genesis_aml::{Handler, Interpreter, Space, Value, lps0};

struct Pretend {
    ec: [u8; 256],
}

impl Handler for Pretend {
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64> {
        Some(match space {
            Space::EmbeddedControl => (0..width as u64).fold(0, |v, i| v | (self.ec[((address + i) & 0xFF) as usize] as u64) << (8 * i)),
            _ => 0,
        })
    }

    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()> {
        if space == Space::EmbeddedControl {
            for i in 0..width as u64 {
                self.ec[((address + i) & 0xFF) as usize] = (value >> (8 * i)) as u8;
            }
        }
        Some(())
    }

    fn notify(&mut self, path: &str, value: u64) {
        println!("    Notify ({path}, {value:#x})");
    }
}

fn show(aml: &mut Interpreter, hw: &mut Pretend, path: &str, args: &[Value]) -> Option<Value> {
    match aml.evaluate(path, args, hw) {
        Ok(value) => {
            println!("  {path} = {value:?}");
            Some(value)
        }
        Err(e) => {
            println!("  {path}: {e}");
            None
        }
    }
}

fn main() {
    let mut ec = [0u8; 256];
    let mut tables = Vec::new();
    for arg in std::env::args().skip(1) {
        if let Some(path) = arg.strip_prefix("--ec=") {
            let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
            ec[..bytes.len().min(256)].copy_from_slice(&bytes[..bytes.len().min(256)]);
        } else {
            tables.push(std::fs::read(&arg).unwrap_or_else(|e| panic!("{arg}: {e}")));
        }
    }
    let mut hw = Pretend { ec };
    let mut aml = Interpreter::new();
    for table in &tables {
        if let Err(e) = aml.load(table, &mut hw) {
            println!("couldn't load a table: {e}");
        }
    }
    println!("Loaded {} objects ({} parts skipped)", aml.len(), aml.problems().len());

    println!("\nSleep states:");
    for state in ["_S0_", "_S1_", "_S2_", "_S3_", "_S4_", "_S5_"] {
        let path = format!("\\{state}");
        if aml.exists(&path) {
            show(&mut aml, &mut hw, &path, &[]);
        } else {
            println!("  {state}: none");
        }
    }

    let lids = aml.devices_with_id("PNP0C0D", &mut hw);
    println!("\nLids: {lids:?}");
    for lid in &lids {
        show(&mut aml, &mut hw, &format!("{lid}._LID"), &[]);
        if aml.exists(&format!("{lid}._PRW")) {
            show(&mut aml, &mut hw, &format!("{lid}._PRW"), &[]);
        }
    }
    // The embedded controller's events that tell the lid (run each and
    // see what it notifies).
    let ecs = aml.devices_with_id("PNP0C09", &mut hw);
    for ec in &ecs {
        if aml.exists(&format!("{ec}._REG")) {
            let _ = aml.evaluate(&format!("{ec}._REG"), &[Value::Integer(3), Value::Integer(1)], &mut hw);
        }
        for query in aml.children(ec).into_iter().filter(|p| p.rsplit('.').next().is_some_and(|n| n.starts_with("_Q"))) {
            let mut seen = Recorder::default();
            let _ = aml.evaluate(&query, &[], &mut seen);
            let lid = seen.notified.iter().filter(|(path, _)| lids.contains(path)).count();
            if lid > 0 {
                println!("  {query} tells the lid: {:?}", seen.notified);
            }
        }
    }

    let devices = aml.devices_with_id(lps0::ID, &mut hw);
    println!("\nLow-power S0 idle devices: {devices:?}");
    for device in &devices {
        for (name, uuid, revision) in [("Intel", lps0::INTEL, 1), ("Microsoft", lps0::MICROSOFT, 0)] {
            let args = lps0::arguments(&uuid, revision, 0);
            match aml.evaluate(&format!("{device}._DSM"), &args, &mut hw) {
                Ok(value) => {
                    let mask = lps0::function_mask(&value);
                    println!("  {name}'s UUID (revision {revision}): {value:?}, functions {mask:?}");
                }
                Err(e) => println!("  {name}'s UUID: {e}"),
            }
        }
        // Its constraints (Intel's function 1): which devices must be in
        // which state for the platform to reach S0ix.
        let args = lps0::arguments(&lps0::INTEL, 1, lps0::CONSTRAINTS);
        match aml.evaluate(&format!("{device}._DSM"), &args, &mut hw) {
            Ok(value) => {
                let list = lps0::constraints(&value);
                if list.is_empty() {
                    println!("  constraints: none enabled ({value:?})");
                }
                for (path, state) in list {
                    println!("  constraint: {path} in D{state} or deeper");
                }
            }
            Err(e) => println!("  constraints: {e}"),
        }
    }
}

/// A pretend embedded controller that only records notifications.
#[derive(Default)]
struct Recorder {
    notified: Vec<(String, u64)>,
}

impl Handler for Recorder {
    fn read(&mut self, _: Space, _: u64, _: u8) -> Option<u64> {
        Some(0)
    }

    fn write(&mut self, _: Space, _: u64, _: u8, _: u64) -> Option<()> {
        Some(())
    }

    fn notify(&mut self, path: &str, value: u64) {
        self.notified.push((String::from(path), value));
    }
}
