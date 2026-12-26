//! The host: this PC's side of Bluetooth, above the controller. It does no
//! I/O itself. What the controller says goes in ([`Host::event`],
//! [`Host::data`]), so does the time ([`Host::tick`]) and what the user
//! asks; what's to be sent and done comes out ([`Host::output`]). So the
//! same code runs in the kernel, over USB, and in tests against a
//! simulated controller ([`crate::sim`]).
//!
//! Commands go one at a time: the next waits until the controller has
//! answered the last. One that isn't answered within a few seconds means
//! the controller has stopped working, and the host says so
//! ([`State::Failed`]).

mod discovery;
mod hid;
mod links;
mod pairing;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::bond::Bond;
use crate::bytes::{Address, Reader};
use crate::devices::{Around, Found, Transport};
use crate::hci::{self, Event};
use crate::input::Movement;
use crate::l2cap;

use discovery::{Discovery, Scan};
use links::{Connecting, Link, Pool};
use pairing::Known;

pub use pairing::{MOST_BONDS, Pairing, Step};

/// How long the controller has to answer a command.
const ANSWER_MS: u64 = 4000;
/// How many commands may wait their turn (far more than ever do).
const MOST_COMMANDS: usize = 256;

/// The services a device may ask for a channel to: HID's, which keyboards
/// and mice open when they come back by themselves.
const SERVICES: &[u16] = &[l2cap::HID_CONTROL, l2cap::HID_INTERRUPT];

/// The name devices see when they're connected to (nothing can find this
/// PC: it's never discoverable).
const NAME: &[u8] = b"Genesis";
/// Its class: a laptop.
const CLASS: [u8; 3] = [0x0C, 0x01, 0x00];

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum State {
    /// The controller is being reset and set up.
    SettingUp,
    Ready,
    /// It stopped; why.
    Failed(String),
}

/// What the host wants done.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Output {
    /// A command packet for the controller.
    Command(Vec<u8>),
    /// A data packet for the controller.
    Data(Vec<u8>),
    /// A device was paired: to be kept ([`Host::set_bonds`]).
    Keep(Bond),
    /// The keys down on a keyboard now, as a USB one's boot report says
    /// them (`device` tells keyboards apart).
    Keys { device: u16, report: [u8; 8] },
    /// A mouse moved, or its buttons changed.
    Moved(Movement),
    /// A line for the log (no names or addresses in it: people share it).
    Log(String),
}

/// What the controller can do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Local {
    pub address: Address,
    pub version: u8,
    /// Classic Bluetooth, with Secure Simple Pairing (without that, only
    /// the old PIN pairing is left, which Genesis doesn't do).
    pub classic: bool,
    pub low_energy: bool,
    /// Classic Secure Connections: P-256 and AES-CCM.
    pub secure_connections: bool,
    extended_inquiry: bool,
    inquiry_signal: bool,
    extended_features: bool,
}

/// How far setting up is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SetUp {
    Asking,
    AskingMore,
    Telling,
    Done,
}

pub struct Host {
    now: u64,
    random: Box<dyn FnMut(&mut [u8]) + Send>,
    output: VecDeque<Output>,
    state: State,
    step: SetUp,
    local: Local,
    /// Commands waiting, and the one being answered (and since when).
    commands: VecDeque<Vec<u8>>,
    asked: Option<(Vec<u8>, u64)>,
    /// The controller takes a command now.
    allowed: bool,
    around: Around,
    discovery: Option<Discovery>,
    scan: Scan,
    /// The controller refused to scan: not asked again until then.
    scan_again: u64,
    connecting: Option<Connecting>,
    links: Vec<Link>,
    /// Data for connections the controller hasn't said are made yet: its
    /// events and data come separate ways, and data may be first.
    early: Vec<(u64, Vec<u8>)>,
    /// A paired device that asked to connect, and may (since when).
    accepting: Option<(Address, u64)>,
    /// This PC listens for classic devices calling it.
    page_scan: bool,
    known: Vec<Known>,
    pairing: Option<Pairing>,
    /// The user said a device that can't be checked is all right.
    accepted_unchecked: bool,
    /// The controller's room for data; Low Energy may have its own.
    classic_pool: Pool,
    le_pool: Pool,
}

impl Host {
    /// A host for a controller that's running. `random` gives random
    /// numbers fit for keys.
    pub fn new(random: Box<dyn FnMut(&mut [u8]) + Send>) -> Host {
        Host {
            now: 0,
            random,
            output: VecDeque::new(),
            state: State::SettingUp,
            step: SetUp::Asking,
            local: Local::default(),
            commands: VecDeque::new(),
            asked: None,
            allowed: true,
            around: Around::new(),
            discovery: None,
            scan: Scan::Off,
            scan_again: 0,
            connecting: None,
            links: Vec::new(),
            early: Vec::new(),
            accepting: None,
            page_scan: false,
            known: Vec::new(),
            pairing: None,
            accepted_unchecked: false,
            classic_pool: Pool::default(),
            le_pool: Pool::default(),
        }
    }

    /// Resets the controller and sets it up. ([`Host::state`] says when
    /// it's ready.)
    pub fn start(&mut self, now: u64) {
        self.now = now;
        self.state = State::SettingUp;
        self.step = SetUp::Asking;
        self.commands.clear();
        self.asked = None;
        self.allowed = true;
        self.drop_everything();
        for opcode in [hci::RESET, hci::READ_LOCAL_VERSION, hci::READ_BD_ADDR, hci::READ_LOCAL_FEATURES, hci::READ_BUFFER_SIZE] {
            self.command(opcode, &[]);
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn local(&self) -> &Local {
        &self.local
    }

    /// The devices around, the ones Genesis can use first.
    pub fn around(&self) -> Vec<Found> {
        self.around.sorted()
    }

    /// The next thing to send or do.
    pub fn output(&mut self) -> Option<Output> {
        self.output.pop_front()
    }

    /// What time it is, in milliseconds, before anything is asked of the
    /// host or given to it: what it asks the controller then has all its
    /// time to be answered, however long ago the last tick was.
    pub fn at(&mut self, now: u64) {
        self.now = self.now.max(now);
    }

    /// The time, in milliseconds: call it often (every few milliseconds
    /// while something is connected), once what has come is given to it.
    pub fn tick(&mut self, now: u64) {
        self.at(now);
        if let Some((packet, since)) = &self.asked
            && self.now - since > ANSWER_MS
        {
            let opcode = opcode_of(packet);
            self.fail(format!("the controller didn't answer command {opcode:#06x}"));
        }
        if self.state == State::Ready {
            self.discovery_tick();
            self.links_tick();
            self.pairing_tick();
        }
    }

    fn fail(&mut self, why: String) {
        self.log(format!("Stopped: {why}."));
        self.state = State::Failed(why);
        self.commands.clear();
        self.asked = None;
        self.drop_everything();
    }

    /// The controller starts anew, or stopped: nothing's going on in it.
    fn drop_everything(&mut self) {
        self.discovery = None;
        self.scan = Scan::Off;
        self.connecting = None;
        for handle in self.links.iter().map(|l| l.handle).collect::<Vec<_>>() {
            self.let_go(handle);
        }
        self.links.clear();
        self.early.clear();
        self.accepting = None;
        self.page_scan = false;
        self.pairing = None;
    }

    fn log(&mut self, line: String) {
        self.output.push_back(Output::Log(line));
    }

    // Commands.

    fn command(&mut self, opcode: u16, parameters: &[u8]) {
        if matches!(self.state, State::Failed(_)) || self.commands.len() >= MOST_COMMANDS {
            return;
        }
        self.commands.push_back(hci::command(opcode, parameters));
        self.send_next();
    }

    fn send_next(&mut self) {
        if self.asked.is_some() || !self.allowed {
            return;
        }
        if let Some(packet) = self.commands.pop_front() {
            self.asked = Some((packet.clone(), self.now));
            self.output.push_back(Output::Command(packet));
        }
    }

    /// The controller answered a command: with what it returned (its
    /// status first), or only a status.
    fn answered(&mut self, allowed: u8, opcode: u16, returned: &[u8]) {
        self.allowed = allowed != 0;
        let asked = match self.asked.take() {
            Some((packet, _)) if opcode_of(&packet) == opcode => Some(packet),
            // (Opcode 0 only says how many commands it takes now.)
            other => {
                self.asked = other;
                None
            }
        };
        if let Some(packet) = asked {
            let status = returned.first().copied().unwrap_or(0xFF);
            let parameters = packet.get(3..).unwrap_or(&[]);
            if self.state == State::SettingUp {
                self.set_up(opcode, status, returned);
            } else {
                self.answer(opcode, parameters, status, returned);
            }
        }
        self.send_next();
        if self.state == State::SettingUp && self.asked.is_none() && self.commands.is_empty() {
            self.next_step();
        }
    }

    /// An answer once it's set up: `parameters` are what the command was
    /// sent with.
    fn answer(&mut self, opcode: u16, parameters: &[u8], status: u8, returned: &[u8]) {
        let handle = Reader::new(parameters).u16().unwrap_or(0);
        match opcode {
            hci::INQUIRY if status != 0 => self.inquiry_over(status),
            hci::REMOTE_NAME_REQUEST if status != 0 => self.name_over(None),
            hci::LE_SET_SCAN_ENABLE if status != 0 => self.scan_refused(status),
            hci::CREATE_CONNECTION | hci::LE_CREATE_CONNECTION if status != 0 => self.connect_failed(status),
            hci::ACCEPT_CONNECTION if status != 0 => self.accepting = None,
            hci::DISCONNECT if status != 0 => self.disconnected(handle, status),
            hci::AUTHENTICATION_REQUESTED | hci::SET_CONNECTION_ENCRYPTION | hci::LE_ENABLE_ENCRYPTION if status != 0 => {
                self.link_failed(handle, hci::error_name(status));
            }
            hci::READ_ENCRYPTION_KEY_SIZE => self.key_size(status, returned),
            _ => {}
        }
    }

    // Setting up.

    fn set_up(&mut self, opcode: u16, status: u8, returned: &[u8]) {
        let mut r = Reader::new(returned.get(1..).unwrap_or(&[]));
        if status != 0 {
            // What it can't do without; the rest is only noted.
            if self.step == SetUp::Asking || opcode == hci::SET_EVENT_MASK {
                return self.fail(format!("the controller refused command {opcode:#06x} ({status:#04x})"));
            }
            self.log(format!("The controller refused command {opcode:#06x} ({status:#04x})."));
        }
        match opcode {
            hci::READ_LOCAL_VERSION => self.local.version = r.u8().unwrap_or(0),
            hci::READ_BD_ADDR => self.local.address = r.address().unwrap_or_default(),
            hci::READ_LOCAL_FEATURES => {
                let features = r.array::<8>().map_or(0, u64::from_le_bytes);
                let has = |bit: u32| features >> bit & 1 != 0;
                self.local.classic = !has(37) && has(51);
                self.local.low_energy = has(38);
                self.local.inquiry_signal = has(30);
                self.local.extended_inquiry = has(48);
                self.local.extended_features = has(63);
            }
            hci::READ_BUFFER_SIZE => {
                let (size, _, total) = (r.u16().unwrap_or(0), r.u8(), r.u16().unwrap_or(0));
                self.classic_pool = Pool::new(size, total);
            }
            hci::LE_READ_BUFFER_SIZE => {
                let (size, total) = (r.u16().unwrap_or(0), r.u8().unwrap_or(0));
                self.le_pool = if size == 0 { Pool::default() } else { Pool::new(size, total as u16) };
            }
            // Page 2: Secure Connections is bit 8.
            hci::READ_LOCAL_EXTENDED_FEATURES if status == 0 => {
                let (page, _most) = (r.u8(), r.u8());
                let features = r.array::<8>().map_or(0, u64::from_le_bytes);
                self.local.secure_connections = page == Some(2) && features >> 8 & 1 != 0;
            }
            hci::WRITE_SIMPLE_PAIRING_MODE if status != 0 => self.local.classic = false,
            hci::WRITE_SECURE_CONNECTIONS_SUPPORT if status != 0 => self.local.secure_connections = false,
            hci::LE_SET_EVENT_MASK if status != 0 => self.local.low_energy = false,
            _ => {}
        }
    }

    fn next_step(&mut self) {
        self.step = match self.step {
            SetUp::Asking => {
                if self.local.extended_features {
                    self.command(hci::READ_LOCAL_EXTENDED_FEATURES, &[2]);
                }
                if self.local.low_energy {
                    self.command(hci::LE_READ_BUFFER_SIZE, &[]);
                }
                SetUp::AskingMore
            }
            SetUp::AskingMore => {
                self.tell();
                SetUp::Telling
            }
            SetUp::Telling | SetUp::Done => {
                self.state = State::Ready;
                let local = &self.local;
                let line = format!(
                    "Set up: Bluetooth {}; classic {}{}, Low Energy {}.",
                    hci::version_name(local.version),
                    if local.classic { "yes" } else { "no" },
                    if local.secure_connections { " (with Secure Connections)" } else { "" },
                    if local.low_energy { "yes" } else { "no" },
                );
                self.log(line);
                SetUp::Done
            }
        };
        // (Nothing to ask or tell in that step: the next one.)
        if self.state == State::SettingUp && self.asked.is_none() && self.commands.is_empty() {
            self.next_step();
        }
    }

    /// What the controller is told: the events to send, who this PC is, and
    /// that pairing is the newer kind. Nothing can find or connect to it.
    fn tell(&mut self) {
        self.command(hci::SET_EVENT_MASK, &hci::event_mask());
        if self.local.low_energy {
            self.command(hci::LE_SET_EVENT_MASK, &hci::le_event_mask());
        }
        if !self.local.classic {
            return;
        }
        self.command(hci::WRITE_SIMPLE_PAIRING_MODE, &[1]);
        if self.local.secure_connections {
            self.command(hci::WRITE_SECURE_CONNECTIONS_SUPPORT, &[1]);
        }
        if self.local.low_energy {
            self.command(hci::WRITE_LE_HOST_SUPPORT, &[1, 0]);
        }
        // Inquiry results with the signal, or with everything (2).
        let mode = if self.local.extended_inquiry { 2 } else { self.local.inquiry_signal as u8 };
        self.command(hci::WRITE_INQUIRY_MODE, &[mode]);
        // Devices may change roles (bit 0) and doze between reports (2).
        self.command(hci::WRITE_DEFAULT_LINK_POLICY, &[0x05, 0x00]);
        self.command(hci::WRITE_CLASS_OF_DEVICE, &CLASS);
        let mut name = [0u8; 248];
        name[..NAME.len()].copy_from_slice(NAME);
        self.command(hci::WRITE_LOCAL_NAME, &name);
        self.command(hci::WRITE_SCAN_ENABLE, &[0]);
    }

    // Events.

    /// An event packet from the controller.
    pub fn event(&mut self, packet: &[u8]) {
        if matches!(self.state, State::Failed(_)) {
            return;
        }
        let Some(event) = hci::event(packet) else { return };
        match event {
            Event::Complete { allowed, opcode, returned } => return self.answered(allowed, opcode, &returned),
            Event::Status { allowed, opcode, status } => return self.answered(allowed, opcode, &[status]),
            Event::HardwareError(code) => return self.fail(format!("the controller had a hardware error ({code:#04x})")),
            _ => {}
        }
        if self.state != State::Ready {
            return;
        }
        match event {
            Event::InquiryComplete { status } => self.inquiry_over(status),
            Event::Inquired(results) => self.inquired(&results),
            Event::Named { status, address, name } => self.name_over((status == 0).then_some((address, name.as_slice()))),
            Event::Advertised(reports) => self.advertised(&reports),
            // (Kind 1 is a data link; the others, for calls, aren't used.)
            Event::Connected { status, handle, address, kind: 1 } => self.connection_made(status, handle, address, Transport::Classic, true),
            Event::LeConnected { status, handle, role, address, .. } => self.connection_made(status, handle, address, Transport::LowEnergy, role == 0),
            Event::ConnectionRequest { address, kind, .. } => self.connection_asked(address, kind),
            Event::Disconnected { status: 0, handle, reason } => self.disconnected(handle, reason),
            Event::Sent(counts) => self.sent(&counts),
            other => self.security_event(&other),
        }
    }
}

fn opcode_of(packet: &[u8]) -> u16 {
    Reader::new(packet).u16().unwrap_or(0)
}
