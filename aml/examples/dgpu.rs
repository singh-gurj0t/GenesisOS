//! What a PC's saved ACPI tables do to turn a PCI Express device off and on
//! (a discrete graphics card, say): its methods and power resources, and
//! every access the firmware's own code makes running them, with a pretend
//! machine that remembers what was written (reads of anything not written
//! give `--read=ADDRESS=VALUE`'s value, or zero).
//!
//!   cargo run -p genesis-aml --example dgpu -- [--trace=PATH ...] [--read=0xADDR=VALUE ...] dsdt.aml ssdt*.aml
//!
//! With no `--trace`, it lists the root ports that have power resources
//! (`_PR0`/`_PR3`) and what's under them; `--trace=\_SB.PC00.PEG1.PG01._OFF`
//! runs that method and shows what it touched.

use std::collections::BTreeMap;

use genesis_aml::{Handler, Interpreter, Space, Value};

#[derive(Default)]
struct Pretend {
    memory: BTreeMap<(String, u64), u64>,
    reads: BTreeMap<u64, u64>,
    trace: bool,
    steps: usize,
}

fn space_name(space: Space) -> String {
    format!("{space:?}")
}

impl Handler for Pretend {
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64> {
        let value = self.memory.get(&(space_name(space), address)).copied().or_else(|| self.reads.get(&address).copied()).unwrap_or(0);
        if self.trace && self.steps < 400 {
            println!("    read  {space:?} {address:#x} ({width}) = {value:#x}");
        }
        self.steps += 1;
        Some(value)
    }

    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()> {
        if self.trace && self.steps < 400 {
            println!("    write {space:?} {address:#x} ({width}) = {value:#x}");
        }
        self.steps += 1;
        self.memory.insert((space_name(space), address), value);
        Some(())
    }

    fn sleep(&mut self, ms: u64) {
        if self.trace {
            println!("    sleep {ms} ms");
        }
    }

    fn stall(&mut self, us: u64) {
        if self.trace {
            println!("    stall {us} us");
        }
    }

    fn notify(&mut self, path: &str, value: u64) {
        println!("    Notify ({path}, {value:#x})");
    }
}

fn main() {
    let mut tables = Vec::new();
    let mut traces = Vec::new();
    let mut hw = Pretend::default();
    for arg in std::env::args().skip(1) {
        if let Some(path) = arg.strip_prefix("--trace=") {
            traces.push(path.to_string());
        } else if let Some(read) = arg.strip_prefix("--read=") {
            let (address, value) = read.split_once('=').expect("--read=0xADDRESS=VALUE");
            let number = |text: &str| u64::from_str_radix(text.trim_start_matches("0x"), if text.starts_with("0x") { 16 } else { 10 }).expect("a number");
            hw.reads.insert(number(address), number(value));
        } else {
            tables.push(std::fs::read(&arg).unwrap_or_else(|e| panic!("{arg}: {e}")));
        }
    }
    let mut aml = Interpreter::new();
    for table in &tables {
        if let Err(e) = aml.load(table, &mut hw) {
            println!("couldn't load a table: {e}");
        }
    }
    println!("Loaded {} objects ({} parts skipped)", aml.len(), aml.problems().len());

    if traces.is_empty() {
        for device in aml.devices() {
            let has = |name: &str| aml.exists(&format!("{device}.{name}"));
            if !(has("_PR0") || has("_PR3")) || !device.contains("PEG") {
                continue;
            }
            println!("\n{device}");
            for child in aml.children(&device) {
                println!("  {child}: {}", aml.kind(&child).unwrap_or("?"));
                if aml.kind(&child) == Some("device") {
                    for inner in aml.children(&child) {
                        println!("    {inner}: {}", aml.kind(&inner).unwrap_or("?"));
                    }
                }
            }
            for name in ["_PR0", "_PR3", "_STA", "_ADR"] {
                let path = format!("{device}.{name}");
                if aml.exists(&path) {
                    match aml.evaluate(&path, &[], &mut hw) {
                        Ok(value) => println!("  {name} = {value:?}"),
                        Err(e) => println!("  {name}: {e}"),
                    }
                }
            }
        }
        return;
    }
    hw.trace = true;
    for path in traces {
        hw.steps = 0;
        println!("\n{path}:");
        match aml.evaluate(&path, &[], &mut hw) {
            Ok(value) => println!("  = {value:?} ({} accesses)", hw.steps),
            Err(e) => println!("  failed: {e} ({} accesses)", hw.steps),
        }
    }
    let _ = Value::None;
}
