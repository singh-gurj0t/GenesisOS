//! An interpreter for AML, the bytecode the firmware's ACPI tables describe
//! a PC's own hardware in: where the battery is and how to read it, what the
//! Fn keys do, what the charger says.
//!
//! The tables (the DSDT, then the SSDTs) are loaded into a namespace of
//! named objects (devices, methods, values, and fields over "operation
//! regions", which are memory, I/O ports, PCI configuration space or the
//! embedded controller); then methods are run by name. Everything that
//! touches hardware goes through a [`Handler`], so the same interpreter runs
//! in the kernel and, on the build machine, against a PC's saved tables with
//! a pretend embedded controller.
//!
//! What a laptop's battery and hotkeys need is here: integers, strings,
//! buffers and packages, fields (plain, index and bank), buffer fields,
//! control flow, method calls, `Notify`, `Sleep`. Mutexes and events never
//! wait (Genesis runs AML on one thread), `Load` of further tables isn't
//! done, and the only `_OSI` strings answered yes are Windows' (as Linux
//! does, so firmware takes its usual paths).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod battery;
pub mod lpit;
pub mod lps0;
mod name;
mod object;
mod run;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

pub use name::{eisa_id, normalize};
pub use object::Value;
use object::Object;

/// The hardware AML reaches through operation regions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    Memory,
    Io,
    Pci { bus: u8, device: u8, function: u8 },
    /// The embedded controller's 256 bytes.
    EmbeddedControl,
    Cmos,
    /// Any other (SMBus, GPIO, IPMI...): numbered as the tables number them.
    Other(u8),
}

/// What the interpreter asks of the machine it runs on.
pub trait Handler {
    /// Reads `width` bytes (1, 2, 4 or 8) at `address`.
    fn read(&mut self, space: Space, address: u64, width: u8) -> Option<u64>;
    fn write(&mut self, space: Space, address: u64, width: u8, value: u64) -> Option<()>;
    fn sleep(&mut self, _ms: u64) {}
    fn stall(&mut self, _us: u64) {}
    /// A device was told something: 0x80 "status changed", 0x86 and 0x87
    /// "brightness up/down" for a screen, and so on.
    fn notify(&mut self, _path: &str, _value: u64) {}
    /// A clock counting in 100 ns steps.
    fn timer(&mut self) -> u64 {
        0
    }
    /// What AML stores into `Debug`.
    fn debug(&mut self, _text: &str) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Bytes that aren't AML (or AML this doesn't know), at this offset.
    Parse(usize),
    NotFound(String),
    /// A value of the wrong kind for what was done with it.
    Type(&'static str),
    Unsupported(&'static str),
    /// The handler couldn't reach the hardware.
    Hardware(Space, u64),
    DivideByZero,
    /// It ran too long (most likely waiting on hardware that never answered).
    TooLong,
    TooDeep,
    /// The firmware's own `Fatal`.
    Fatal,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Error::Parse(at) => write!(f, "unreadable AML at {at:#x}"),
            Error::NotFound(name) => write!(f, "{name} not found"),
            Error::Type(what) => write!(f, "wrong kind of value: {what}"),
            Error::Unsupported(what) => write!(f, "{what} isn't supported"),
            Error::Hardware(space, address) => write!(f, "no answer from {space:?} at {address:#x}"),
            Error::DivideByZero => write!(f, "divided by zero"),
            Error::TooLong => write!(f, "ran too long"),
            Error::TooDeep => write!(f, "methods called too deep"),
            Error::Fatal => write!(f, "the firmware reported a fatal error"),
        }
    }
}

/// How many steps one evaluation may take, and loading a table.
const STEPS: u64 = 5_000_000;
const LOAD_STEPS: u64 = 50_000_000;

/// The namespace, and what was found wrong while loading it.
pub struct Interpreter {
    objects: BTreeMap<String, Object>,
    /// Methods the tables say exist elsewhere, with how many arguments.
    externals: BTreeMap<String, u8>,
    problems: Vec<String>,
    /// How much stack running AML may take (it nests as deep as the AML).
    stack_limit: usize,
}

// The shared buffers inside are only ever reached through `&mut self`.
unsafe impl Send for Interpreter {}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpreter {
    /// A namespace with what every one starts with: the root scopes, `_OSI`,
    /// `_OS`, `_REV` and the global lock.
    pub fn new() -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(String::from(name::ROOT), Object::Scope);
        for scope in ["_GPE", "_PR_", "_SB_", "_SI_", "_TZ_"] {
            objects.insert(normalize(scope), Object::Scope);
        }
        objects.insert(normalize("_OSI"), Object::Osi);
        objects.insert(normalize("_OS_"), Object::String(String::from("Microsoft Windows NT")));
        objects.insert(normalize("_REV"), Object::Integer(2));
        objects.insert(normalize("_GL_"), Object::Mutex);
        Interpreter { objects, externals: BTreeMap::new(), problems: Vec::new(), stack_limit: 48 * 1024 }
    }

    /// How much stack running AML may take before it stops with
    /// [`Error::TooDeep`]: each level of nesting takes about 700 bytes, and
    /// a laptop's battery methods about 18 KiB. 48 KiB unless set.
    pub fn set_stack_limit(&mut self, bytes: usize) {
        self.stack_limit = bytes;
    }

    /// Loads a table (DSDT or SSDT, header and all): its objects go into the
    /// namespace, and the code outside methods runs. Parts that can't be
    /// read are skipped and noted in [`problems`](Self::problems).
    pub fn load(&mut self, table: &[u8], hw: &mut dyn Handler) -> Result<(), Error> {
        if table.len() < 36 {
            return Err(Error::Parse(0));
        }
        let length = (u32::from_le_bytes([table[4], table[5], table[6], table[7]]) as usize).min(table.len());
        let wide = table[8] >= 2;
        let code: alloc::rc::Rc<[u8]> = alloc::rc::Rc::from(&table[..length]);
        let mut run = run::Run::new(self, hw, LOAD_STEPS);
        run.load(code, wide)
    }

    /// Runs the method at `path` (or reads the object there) with `args`.
    pub fn evaluate(&mut self, path: &str, args: &[Value], hw: &mut dyn Handler) -> Result<Value, Error> {
        let path = normalize(path);
        let args: Vec<Object> = args.iter().map(Value::to_object).collect();
        let mut run = run::Run::new(self, hw, STEPS);
        let object = run.evaluate(&path, args)?;
        Ok(Value::from_object(&object, Some(&path)))
    }

    /// Stores `value` at `path` as AML's Store would (through a field, into
    /// the hardware).
    pub fn store(&mut self, path: &str, value: Value, hw: &mut dyn Handler) -> Result<(), Error> {
        let path = normalize(path);
        let mut run = run::Run::new(self, hw, STEPS);
        run.store_at(&path, value.to_object())
    }

    /// Whether anything is at `path`.
    pub fn exists(&self, path: &str) -> bool {
        self.objects.contains_key(&normalize(path))
    }

    /// `name` in `scope` or the nearest scope above it that has it (as
    /// ACPI searches for a single name), if anywhere.
    pub fn find_up(&self, scope: &str, name: &str) -> Option<String> {
        let mut scope = normalize(scope);
        loop {
            let candidate = if scope == name::ROOT { alloc::format!("{scope}{name}") } else { alloc::format!("{scope}.{name}") };
            if self.exists(&candidate) {
                return Some(candidate);
            }
            scope = name::parent(&scope)?.into();
        }
    }

    /// What `path` is ("method", "power resource", "device", ...), if it's
    /// anything.
    pub fn kind(&self, path: &str) -> Option<&'static str> {
        Some(match self.objects.get(&normalize(path))? {
            Object::Method(_) | Object::Osi => "method",
            Object::PowerResource => "power resource",
            Object::Device => "device",
            Object::Integer(_) | Object::String(_) | Object::Buffer(_) | Object::Package(_) | Object::Name(_) => "value",
            Object::Region(_) => "region",
            Object::Field(_) | Object::BufferField { .. } => "field",
            Object::Mutex | Object::Event => "lock",
            _ => "other",
        })
    }

    /// Whether `path` is a device.
    pub fn is_device(&self, path: &str) -> bool {
        matches!(self.objects.get(&normalize(path)), Some(Object::Device))
    }

    /// The paths of every device.
    pub fn devices(&self) -> Vec<String> {
        self.objects.iter().filter(|(_, o)| matches!(o, Object::Device)).map(|(p, _)| p.clone()).collect()
    }

    /// The names directly inside `path`.
    pub fn children(&self, path: &str) -> Vec<String> {
        let path = normalize(path);
        let prefix = if path == name::ROOT { path.clone() } else { alloc::format!("{path}.") };
        self.objects
            .range(prefix.clone()..)
            .take_while(|(p, _)| p.starts_with(&prefix))
            .filter(|(p, _)| p.len() > prefix.len() && !p[prefix.len()..].contains('.'))
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// Devices whose hardware or compatible ID is `id` (`PNP0C0A` for a
    /// battery), present or not.
    pub fn devices_with_id(&mut self, id: &str, hw: &mut dyn Handler) -> Vec<String> {
        let mut found = Vec::new();
        for device in self.devices() {
            let mut ids = Vec::new();
            for which in ["_HID", "_CID"] {
                let path = alloc::format!("{device}.{which}");
                if !self.objects.contains_key(&path) {
                    continue;
                }
                match self.evaluate(&path, &[], hw) {
                    Ok(Value::Package(items)) => ids.extend(items),
                    Ok(value) => ids.push(value),
                    Err(_) => {}
                }
            }
            let matches = ids.iter().any(|v| match v {
                Value::Integer(n) => eisa_id(*n) == id,
                other => other.text().is_some_and(|t| t == id),
            });
            if matches {
                found.push(device);
            }
        }
        found
    }

    /// What couldn't be loaded, one line each.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// How many objects the namespace holds.
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Sets a plain named value (for the operating system's own, or tests).
    pub fn set(&mut self, path: &str, value: Value) {
        let object = value.to_object();
        self.objects.insert(normalize(path), object);
    }
}

#[cfg(test)]
mod tests;
