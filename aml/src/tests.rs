//! AML put together by hand, run against a pretend machine.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Handler, Interpreter, Space, Value, battery};
#[allow(unused_imports)]
use alloc::format;

/// A machine with an embedded controller's 256 bytes and nothing else.
#[derive(Default)]
struct Pretend {
    ec: Vec<u8>,
    notified: Vec<(String, u64)>,
    reads: usize,
}

impl Pretend {
    fn new() -> Self {
        Pretend { ec: vec![0; 256], ..Pretend::default() }
    }
}

impl Handler for Pretend {
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64> {
        // Memory, ports and PCI read as zeros, as on a machine with nothing there.
        if space != Space::EmbeddedControl {
            return Some(0);
        }
        self.reads += 1;
        let mut value = 0;
        for i in 0..width as u64 {
            value |= (*self.ec.get((address + i) as usize)? as u64) << (8 * i);
        }
        Some(value)
    }

    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()> {
        if space != Space::EmbeddedControl {
            return Some(());
        }
        for i in 0..width as u64 {
            *self.ec.get_mut((address + i) as usize)? = (value >> (8 * i)) as u8;
        }
        Some(())
    }

    fn notify(&mut self, path: &str, value: u64) {
        self.notified.push((String::from(path), value));
    }
}

// A small assembler.

fn length(value: usize) -> Vec<u8> {
    if value < 64 {
        vec![value as u8]
    } else {
        assert!(value < 4096);
        vec![0x40 | (value & 0xF) as u8, (value >> 4) as u8]
    }
}

/// A PkgLength (which counts itself) and what it measures.
fn pkg(content: &[u8]) -> Vec<u8> {
    let total = if content.len() + 1 < 64 { content.len() + 1 } else { content.len() + 2 };
    let mut out = length(total);
    out.extend_from_slice(content);
    out
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn table(body: &[u8]) -> Vec<u8> {
    let mut t = Vec::new();
    t.extend_from_slice(b"DSDT");
    t.extend_from_slice(&((36 + body.len()) as u32).to_le_bytes());
    t.push(2);
    t.push(0);
    t.extend_from_slice(b"GENSIS");
    t.extend_from_slice(b"TESTTABL");
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(b"GNSS");
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(body);
    t
}

fn method(name: &[u8; 4], args: u8, body: &[u8]) -> Vec<u8> {
    cat(&[&[0x14], &pkg(&cat(&[name, &[args], body]))])
}

fn device(name: &[u8], body: &[u8]) -> Vec<u8> {
    cat(&[&[0x5B, 0x82], &pkg(&cat(&[name, body]))])
}

fn scope(name: &[u8], body: &[u8]) -> Vec<u8> {
    cat(&[&[0x10], &pkg(&cat(&[name, body]))])
}

fn if_(predicate: &[u8], body: &[u8]) -> Vec<u8> {
    cat(&[&[0xA0], &pkg(&cat(&[predicate, body]))])
}

fn else_(body: &[u8]) -> Vec<u8> {
    cat(&[&[0xA1], &pkg(body)])
}

fn while_(predicate: &[u8], body: &[u8]) -> Vec<u8> {
    cat(&[&[0xA2], &pkg(&cat(&[predicate, body]))])
}

fn byte(v: u8) -> Vec<u8> {
    vec![0x0A, v]
}

fn dword(v: u32) -> Vec<u8> {
    cat(&[&[0x0C], &v.to_le_bytes()])
}

fn string(text: &str) -> Vec<u8> {
    cat(&[&[0x0D], text.as_bytes(), &[0]])
}

fn ret(value: &[u8]) -> Vec<u8> {
    cat(&[&[0xA4], value])
}

fn store(value: &[u8], target: &[u8]) -> Vec<u8> {
    cat(&[&[0x70], value, target])
}

fn op2(op: u8, a: &[u8], b: &[u8]) -> Vec<u8> {
    cat(&[&[op], a, b, &[0x00]])
}

fn lequal(a: &[u8], b: &[u8]) -> Vec<u8> {
    cat(&[&[0x93], a, b])
}

const ARG0: &[u8] = &[0x68];
const ARG1: &[u8] = &[0x69];
const LOCAL0: &[u8] = &[0x60];

fn load(body: &[u8]) -> (Interpreter, Pretend) {
    let mut aml = Interpreter::new();
    let mut hw = Pretend::new();
    aml.load(&table(body), &mut hw).unwrap();
    assert_eq!(aml.problems(), &[] as &[String]);
    (aml, hw)
}

#[test]
fn arithmetic_and_arguments() {
    // Method (TEST, 2) { Return (Add (Multiply (Arg0, 3), Arg1)) }
    let body = method(b"TEST", 2, &ret(&op2(0x72, &op2(0x77, ARG0, &byte(3)), ARG1)));
    let (mut aml, mut hw) = load(&body);
    let result = aml.evaluate("\\TEST", &[Value::Integer(4), Value::Integer(5)], &mut hw).unwrap();
    assert_eq!(result, Value::Integer(17));
}

#[test]
fn else_belongs_to_its_own_if() {
    // If (Arg0 == 1) { If (Arg0 == 2) { Return (9) } } Else { Return (7) }
    // Return (5)
    let inner = if_(&lequal(ARG0, &byte(2)), &ret(&byte(9)));
    let body = cat(&[&if_(&lequal(ARG0, &byte(1)), &inner), &else_(&ret(&byte(7))), &ret(&byte(5))]);
    let (mut aml, mut hw) = load(&method(b"PICK", 1, &body));
    assert_eq!(aml.evaluate("PICK", &[Value::Integer(1)], &mut hw).unwrap(), Value::Integer(5));
    assert_eq!(aml.evaluate("PICK", &[Value::Integer(0)], &mut hw).unwrap(), Value::Integer(7));
}

#[test]
fn loops_and_locals() {
    // Local0 = 0; While (One) { Local0++; If (Local0 == 10) { Break } } Return (Local0)
    let body = cat(&[
        &store(&[0x00], LOCAL0),
        &while_(&[0x01], &cat(&[&[0x75, 0x60], &if_(&lequal(LOCAL0, &byte(10)), &[0xA5])])),
        &ret(LOCAL0),
    ]);
    let (mut aml, mut hw) = load(&method(b"LOOP", 0, &body));
    assert_eq!(aml.evaluate("LOOP", &[], &mut hw).unwrap(), Value::Integer(10));
}

#[test]
fn endless_loops_stop() {
    let body = while_(&[0x01], &[0xA3]);
    let (mut aml, mut hw) = load(&method(b"SPIN", 0, &body));
    assert_eq!(aml.evaluate("SPIN", &[], &mut hw), Err(crate::Error::TooLong));
}

/// Scope (\_SB) { Device (EC0) { OperationRegion (ERAM, EmbeddedControl, 0,
/// 0xFF); Field (ERAM, ByteAcc, NoLock, Preserve) { Offset (0x10), CAP, 16,
/// STA, 3, FLG, 1 } ... } }
fn ec_device(methods: &[u8]) -> Vec<u8> {
    let region = cat(&[&[0x5B, 0x80], b"ERAM", &[0x03], &[0x00], &byte(0xFF)]);
    let fields = cat(&[b"ERAM", &[0x01], &[0x00], &length(0x80), b"CAP_", &length(16), b"STA_", &length(3), b"FLG_", &length(1)]);
    let field = cat(&[&[0x5B, 0x81], &pkg(&fields)]);
    scope(b"\\_SB_", &device(b"EC0_", &cat(&[&region, &field, methods])))
}

#[test]
fn embedded_controller_fields() {
    let methods = cat(&[&method(b"RD__", 0, &ret(b"CAP_")), &method(b"WR__", 1, &store(ARG0, b"FLG_"))]);
    let (mut aml, mut hw) = load(&ec_device(&methods));
    hw.ec[0x10] = 0x34;
    hw.ec[0x11] = 0x12;
    hw.ec[0x12] = 0b101;
    assert_eq!(aml.evaluate("\\_SB.EC0.RD", &[], &mut hw).unwrap(), Value::Integer(0x1234));
    aml.evaluate("\\_SB.EC0.WR", &[Value::Integer(1)], &mut hw).unwrap();
    assert_eq!(hw.ec[0x12], 0b1101, "the bits beside the field are kept");
    // Reading a field directly by path works too.
    assert_eq!(aml.evaluate("\\_SB.EC0.STA", &[], &mut hw).unwrap(), Value::Integer(0b101));
}

#[test]
fn packages_index_and_sizes() {
    // Name (PKG, Package (3) { 1, "two", Buffer (2) { 3, 4 } })
    let buffer = cat(&[&[0x11], &pkg(&cat(&[&byte(2), &[3, 4]]))]);
    let package = cat(&[&[0x12], &pkg(&cat(&[&[3], &[0x01], &string("two"), &buffer]))]);
    let name = cat(&[&[0x08], b"PKG_", &package]);
    // Store (0x55, Index (PKG, 0)); Return (DerefOf (Index (PKG, 0)) + SizeOf (PKG))
    let index = cat(&[&[0x88], b"PKG_", &[0x00], &[0x00]]);
    let body = cat(&[&store(&byte(0x55), &index), &ret(&op2(0x72, &cat(&[&[0x83], &index]), &cat(&[&[0x87], b"PKG_"])))]);
    let (mut aml, mut hw) = load(&cat(&[&name, &method(b"T5__", 0, &body)]));
    assert_eq!(aml.evaluate("T5", &[], &mut hw).unwrap(), Value::Integer(0x58));
    let package = aml.evaluate("PKG", &[], &mut hw).unwrap();
    assert_eq!(package, Value::Package(vec![Value::Integer(0x55), Value::String(String::from("two")), Value::Buffer(vec![3, 4])]));
}

#[test]
fn buffer_fields() {
    // Name (BUF, Buffer (8) {}); CreateDWordField (BUF, 2, DW); Store (0xAABBCCDD, DW); Return (BUF)
    let name = cat(&[&[0x08], b"BUF_", &[0x11], &pkg(&byte(8))]);
    let body = cat(&[&[0x8A], b"BUF_", &byte(2), b"DW__", &store(&dword(0xAABB_CCDD), b"DW__"), &ret(b"BUF_")]);
    let (mut aml, mut hw) = load(&cat(&[&name, &method(b"T6__", 0, &body)]));
    let result = aml.evaluate("T6", &[], &mut hw).unwrap();
    assert_eq!(result, Value::Buffer(vec![0, 0, 0xDD, 0xCC, 0xBB, 0xAA, 0, 0]));
}

#[test]
fn osi_notify_and_strings() {
    // If (\_OSI ("Windows 2015")) { Notify (\_SB.EC0, 0x80) } Return (LEqual ("abc", "abc"))
    let osi = cat(&[b"\\_OSI", &string("Windows 2015")]);
    let notify = cat(&[&[0x86], b"\\", &[0x2E], b"_SB_EC0_", &byte(0x80)]);
    let body = cat(&[&if_(&osi, &notify), &ret(&lequal(&string("abc"), &string("abc")))]);
    let (mut aml, mut hw) = load(&cat(&[&ec_device(&[]), &method(b"T7__", 0, &body)]));
    assert_eq!(aml.evaluate("T7", &[], &mut hw).unwrap(), Value::Integer(u64::MAX));
    assert_eq!(hw.notified, vec![(String::from("\\_SB_.EC0_"), 0x80)]);
    let linux = cat(&[b"\\_OSI", &string("Linux")]);
    let (mut aml, mut hw) = load(&method(b"T8__", 0, &ret(&linux)));
    assert_eq!(aml.evaluate("T8", &[], &mut hw).unwrap(), Value::Integer(0));
}

#[test]
fn a_battery() {
    // Device (BAT0) { Name (_HID, EisaId ("PNP0C0A")) Method (_BST) {
    //   Return (Package (4) { 1, 0x1000, \_SB.EC0.CAP, 11800 }) } }
    // Packages hold names as names: _BST copies the field into one first.
    let hid = cat(&[&[0x08], b"_HID", &dword(0x0A0C_D041)]);
    let pkg_body = cat(&[&[4], &[0x01], &dword(0x1000), &[0x00], &dword(11_800)]);
    let package = cat(&[&[0x12], &pkg(&pkg_body)]);
    let element = cat(&[&[0x88], &[0x60], &byte(2), &[0x00]]);
    // ^EC0.CAP: up to \_SB from the method's device, then two segments.
    let path = cat(&[b"^^", &[0x2E], b"EC0_CAP_"]);
    let bst = cat(&[&store(&package, LOCAL0), &store(&path, &element), &ret(LOCAL0)]);
    let battery_device = scope(b"\\_SB_", &device(b"BAT0", &cat(&[&hid, &method(b"_BST", 0, &bst)])));
    let (mut aml, mut hw) = load(&cat(&[&ec_device(&[]), &battery_device]));
    hw.ec[0x10] = 0x00;
    hw.ec[0x11] = 0x08;
    let found = aml.devices_with_id("PNP0C0A", &mut hw);
    assert_eq!(found, vec![String::from("\\_SB_.BAT0")]);
    let value = aml.evaluate("\\_SB.BAT0._BST", &[], &mut hw).unwrap();
    let status = battery::status(&value).unwrap();
    assert!(status.discharging);
    assert_eq!(status.remaining, Some(0x800));
    assert_eq!(status.voltage, Some(11_800));
}

#[test]
fn bad_parts_are_skipped() {
    // A device holding bytes that aren't AML, then a good one after it.
    let bad = device(b"BAD_", &cat(&[&[0x08], b"GOOD", &[0x01], &[0x5B, 0xEE, 0x00]]));
    let good = device(b"NEXT", &cat(&[&[0x08], b"VALU", &byte(7)]));
    let mut aml = Interpreter::new();
    let mut hw = Pretend::new();
    aml.load(&table(&cat(&[&bad, &good])), &mut hw).unwrap();
    assert_eq!(aml.problems().len(), 1);
    assert!(aml.exists("\\BAD_.GOOD"));
    assert_eq!(aml.evaluate("\\NEXT.VALU", &[], &mut hw).unwrap(), Value::Integer(7));
}

#[test]
fn a_failing_term_skips_only_itself() {
    // Name (A, 1); Store (\NOPE, Local0); Name (B, 2): the Store fails
    // (there's no NOPE), and B is still defined after it.
    let body = cat(&[&[0x08], b"A___", &[0x01], &store(b"\\NOPE", LOCAL0), &[0x08], b"B___", &byte(2)]);
    let mut aml = Interpreter::new();
    let mut hw = Pretend::new();
    aml.load(&table(&body), &mut hw).unwrap();
    assert_eq!(aml.problems().len(), 1);
    assert_eq!(aml.evaluate("B", &[], &mut hw).unwrap(), Value::Integer(2));
}

/// The battery and AC adapter of the PC whose tables are given, with a
/// pretend embedded controller (all zeros, then the values set below). On
/// Windows the DSDT is in the registry; save it and run:
///   $env:GENESIS_DSDT = "dsdt.aml"; cargo test -p genesis-aml -- --ignored
#[test]
#[ignore]
fn a_real_dsdt() {
    let Ok(path) = std::env::var("GENESIS_DSDT") else { return };
    let dsdt = std::fs::read(path).unwrap();
    let mut aml = Interpreter::new();
    let mut hw = Pretend::new();
    let started = std::time::Instant::now();
    aml.load(&dsdt, &mut hw).unwrap();
    std::println!("loaded {} objects in {:?}", aml.len(), started.elapsed());
    for problem in aml.problems() {
        std::println!("problem: {problem}");
    }
    let batteries = aml.devices_with_id("PNP0C0A", &mut hw);
    std::println!("batteries: {batteries:?}");
    assert!(!batteries.is_empty());
    // How much stack running the battery's and the EC's methods takes.
    let base = 0u8;
    let base = &base as *const u8 as usize;
    crate::run::DEEPEST.store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
    let ec = aml.devices_with_id("PNP0C09", &mut hw)[0].clone();
    aml.set("_SB.PC00.GFX0.CLID", Value::Integer(0));
    let _ = aml.evaluate(&std::format!("{ec}._REG"), &[Value::Integer(3), Value::Integer(1)], &mut hw);
    aml.store(&std::format!("{ec}.MBTS"), Value::Integer(1), &mut hw).unwrap();
    for method in ["_STA", "_BIX", "_BST"] {
        aml.evaluate(&std::format!("{}.{method}", batteries[0]), &[], &mut hw).unwrap();
    }
    for q in ["_Q09", "_Q10", "_Q11", "_Q15", "_Q2A", "_Q8A", "_Q9F"] {
        let _ = aml.evaluate(&std::format!("{ec}.{q}"), &[], &mut hw);
    }
    let deepest = crate::run::DEEPEST.load(core::sync::atomic::Ordering::Relaxed);
    std::println!("stack used: {} bytes", base.saturating_sub(deepest));
}

#[test]
fn too_deep_stops_cleanly() {
    let mut expression = ARG0.to_vec();
    for _ in 0..60 {
        expression = op2(0x72, &expression, &byte(1));
    }
    let (mut aml, mut hw) = load(&method(b"DEEP", 1, &ret(&expression)));
    aml.set_stack_limit(8 * 1024);
    assert_eq!(aml.evaluate("DEEP", &[Value::Integer(1)], &mut hw), Err(crate::Error::TooDeep));
    aml.set_stack_limit(512 * 1024);
    assert_eq!(aml.evaluate("DEEP", &[Value::Integer(1)], &mut hw), Ok(Value::Integer(61)));
}

/// How much stack each level of nesting takes: `Add` inside `Add`, 20 deep.
#[test]
#[ignore]
fn stack_per_level() {
    let mut expression = ARG0.to_vec();
    for _ in 0..20 {
        expression = op2(0x72, &expression, &byte(1));
    }
    let (mut aml, mut hw) = load(&method(b"DEEP", 1, &ret(&expression)));
    let base = 0u8;
    let base = &base as *const u8 as usize;
    crate::run::DEEPEST.store(usize::MAX, core::sync::atomic::Ordering::Relaxed);
    assert_eq!(aml.evaluate("DEEP", &[Value::Integer(1)], &mut hw).unwrap(), Value::Integer(21));
    let used = base.saturating_sub(crate::run::DEEPEST.load(core::sync::atomic::Ordering::Relaxed));
    std::println!("stack: {used} bytes for 20 levels, {} a level", used / 20);
}

#[test]
fn what_names_are() {
    // A root port with a power resource (system level 0, order 0) whose
    // `_OFF` returns, a method listing it, and a value.
    let resource = cat(&[&[0x5B, 0x84], &pkg(&cat(&[b"PXP_", &[0x00], &[0x00, 0x00], &method(b"_OFF", 0, &ret(&byte(1)))]))]);
    let port = device(b"PEG1", &cat(&[&resource, &method(b"_PS3", 0, &ret(&byte(0))), &[0x08], b"_ADR", &dword(0x0001_0000)]));
    let (mut aml, mut hw) = load(&port);
    assert_eq!(aml.kind("\\PEG1"), Some("device"));
    assert_eq!(aml.kind("\\PEG1.PXP_"), Some("power resource"));
    assert_eq!(aml.kind("\\PEG1._PS3"), Some("method"));
    assert_eq!(aml.kind("\\PEG1._ADR"), Some("value"));
    assert_eq!(aml.kind("\\PEG1.NONE"), None);
    assert_eq!(aml.evaluate("\\PEG1.PXP_._OFF", &[], &mut hw).unwrap(), Value::Integer(1));
}
