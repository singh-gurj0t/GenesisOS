//! Runs Genesis's battery and Fn-key code on a PC's saved ACPI tables, with a
//! pretend embedded controller, to see what Genesis would do there:
//!
//!   cargo run -p genesis-aml --example battery -- dsdt.aml [ssdt.aml ...]
//!
//! (On Windows, the DSDT is in the registry, under
//! HKEY_LOCAL_MACHINE\HARDWARE\ACPI\DSDT.) The embedded controller's bytes
//! start as zeros, or as the 256 bytes of a file given as `--ec=file`.
//! `--query=11` runs `_Q11` too (what the EC asks for when a key is pressed),
//! `--set=MBRM=2500` sets a field of the EC first, `--define=\_SB.X=1` makes a
//! name the SSDTs would have, and `--trace` shows every access.

use genesis_aml::{Handler, Interpreter, Space, Value, battery};

struct Pretend {
    ec: [u8; 256],
    trace: bool,
}

impl Handler for Pretend {
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64> {
        let value = match space {
            Space::EmbeddedControl => (0..width as u64).fold(0, |v, i| v | (self.ec[((address + i) & 0xFF) as usize] as u64) << (8 * i)),
            _ => 0,
        };
        if self.trace {
            println!("    read  {space:?} {address:#x} ({width}) = {value:#x}");
        }
        Some(value)
    }

    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()> {
        if self.trace {
            println!("    write {space:?} {address:#x} ({width}) = {value:#x}");
        }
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

    fn debug(&mut self, text: &str) {
        if self.trace {
            println!("    debug: {text}");
        }
    }
}

fn main() {
    let mut ec = [0u8; 256];
    let mut tables = Vec::new();
    let mut queries = Vec::new();
    let mut trace = false;
    let mut sets = Vec::new();
    let mut defines = Vec::new();
    for arg in std::env::args().skip(1) {
        if let Some(path) = arg.strip_prefix("--ec=") {
            let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
            ec[..bytes.len().min(256)].copy_from_slice(&bytes[..bytes.len().min(256)]);
        } else if let Some(q) = arg.strip_prefix("--query=") {
            queries.push(q.to_uppercase());
        } else if let Some(set) = arg.strip_prefix("--set=") {
            let (name, value) = set.split_once('=').expect("--set=NAME=value");
            sets.push((name.to_string(), value.parse::<u64>().expect("a number")));
        } else if let Some(define) = arg.strip_prefix("--define=") {
            let (name, value) = define.split_once('=').expect("--define=PATH=value");
            defines.push((name.to_string(), value.parse::<u64>().expect("a number")));
        } else if arg == "--init" {
        } else if arg == "--trace" {
            trace = true;
        } else {
            tables.push(std::fs::read(&arg).unwrap_or_else(|e| panic!("{arg}: {e}")));
        }
    }
    let mut hw = Pretend { ec, trace };
    let mut aml = Interpreter::new();
    let started = std::time::Instant::now();
    for table in &tables {
        if let Err(e) = aml.load(table, &mut hw) {
            println!("couldn't load a table: {e}");
        }
    }
    println!("Loaded {} objects in {:?}", aml.len(), started.elapsed());
    // What other tables (SSDTs) would have defined.
    for (path, value) in &defines {
        aml.set(path, Value::Integer(*value));
    }
    for problem in aml.problems() {
        println!("  problem: {problem}");
    }

    if std::env::args().any(|a| a == "--init") {
        println!("\n_SB._INI:");
        for init in ["_SB._INI", "_SB.PC00._INI"] { show(&mut aml, &mut hw, init, &[]); }
        show(&mut aml, &mut hw, "OSYS", &[]);
    }

    let ecs = aml.devices_with_id("PNP0C09", &mut hw);
    println!("\nEmbedded controllers: {ecs:?}");
    for ec in &ecs {
        for (name, value) in &sets {
            if let Err(e) = aml.store(&format!("{ec}.{name}"), Value::Integer(*value), &mut hw) {
                println!("  couldn't set {name}: {e}");
            }
        }
        show(&mut aml, &mut hw, &format!("{ec}._CRS"), &[]);
        show(&mut aml, &mut hw, &format!("{ec}._GPE"), &[]);
        if aml.exists(&format!("{ec}._REG")) {
            show(&mut aml, &mut hw, &format!("{ec}._REG"), &[Value::Integer(3), Value::Integer(1)]);
        }
        let queries_here: Vec<String> = aml.children(ec).into_iter().filter(|p| p.rsplit('.').next().is_some_and(|n| n.starts_with("_Q"))).collect();
        println!("  queries: {}", queries_here.iter().map(|p| p.rsplit('.').next().unwrap()).collect::<Vec<_>>().join(" "));
        for q in &queries {
            println!("  _Q{q}:");
            show(&mut aml, &mut hw, &format!("{ec}._Q{q}"), &[]);
        }
    }

    for adapter in aml.devices_with_id("ACPI0003", &mut hw) {
        println!("\nAC adapter {adapter}");
        show(&mut aml, &mut hw, &format!("{adapter}._PSR"), &[]);
    }

    for path in aml.devices_with_id("PNP0C0A", &mut hw) {
        println!("\nBattery {path}");
        show(&mut aml, &mut hw, &format!("{path}._STA"), &[]);
        let extended = aml.exists(&format!("{path}._BIX"));
        let method = if extended { "_BIX" } else { "_BIF" };
        let info = show(&mut aml, &mut hw, &format!("{path}.{method}"), &[]).and_then(|v| battery::info(&v, extended));
        println!("  {info:?}");
        let mut status = show(&mut aml, &mut hw, &format!("{path}._BST"), &[]).and_then(|v| battery::status(&v));
        // (What Genesis does when the firmware keeps the rate to itself.)
        if let Some(status) = status.as_mut().filter(|s| s.rate.is_none()) {
            status.rate = rate_from_current(&mut aml, &mut hw, &path);
            println!("  rate from the controller's current: {:?}", status.rate);
        }
        println!("  {status:?}");
        if let (Some(info), Some(status)) = (info, status) {
            println!("  {:?}% , {:?} minutes", battery::percent(&info, &status), battery::minutes_left(&info, &status));
        }
    }
}

/// The battery's rate from its embedded controller's current (`MCUR`),
/// converted by the firmware's own `ATOW`, as HP's `UPBS` does when its
/// `BRTM` is on (see `battery::current_size`).
fn rate_from_current(aml: &mut Interpreter, hw: &mut Pretend, battery: &str) -> Option<u64> {
    let ec = aml.devices_with_id("PNP0C09", hw).into_iter().next()?;
    let raw = aml.evaluate(&format!("{ec}.MCUR"), &[], hw).ok()?.integer()?;
    let current = battery::current_size(raw)?;
    let atow = aml.find_up(battery, "ATOW").or_else(|| aml.find_up(&ec, "ATOW"))?;
    println!("  {ec}.MCUR = {raw:#x}: {current} mA; {atow}");
    aml.evaluate(&atow, &[Value::Integer(current)], hw).ok()?.integer()
}

fn show(aml: &mut Interpreter, hw: &mut Pretend, path: &str, args: &[Value]) -> Option<Value> {
    let started = std::time::Instant::now();
    match aml.evaluate(path, args, hw) {
        Ok(value) => {
            println!("  {path} = {value:?}  ({:?})", started.elapsed());
            Some(value)
        }
        Err(e) => {
            println!("  {path}: {e}");
            None
        }
    }
}
