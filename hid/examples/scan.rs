//! Runs the touchpad search on ACPI tables saved as files, to see what
//! Genesis would find on a PC without booting it there:
//!
//!   cargo run -p genesis-hid --example scan -- dsdt.aml ssdt1.aml ...
//!
//! (On Windows, the DSDT is in the registry, under
//! HKEY_LOCAL_MACHINE\HARDWARE\ACPI\DSDT.)

fn main() {
    let tables: Vec<Vec<u8>> = std::env::args().skip(1).map(|path| std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))).collect();
    let tables: Vec<&[u8]> = tables.iter().map(|t| t.as_slice()).collect();
    let found = genesis_hid::acpi::find(&tables);
    if found.is_empty() {
        println!("No HID-over-I2C devices found.");
    }
    for device in found {
        println!("{device:#?}");
    }
}
