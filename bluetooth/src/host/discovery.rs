//! Finding devices: a classic inquiry and a Low Energy scan at once, then
//! the names of classic devices that didn't say theirs.

use alloc::collections::VecDeque;

use super::{Host, State};
use crate::bytes::Address;
use crate::devices::Transport;
use crate::hci::{self, Advertisement, InquiryResult};

/// How long to look: classic inquiry's usual 8 units of 1.28 seconds.
const INQUIRY_UNITS: u8 = 8;
pub(super) const LOOK_MS: u64 = INQUIRY_UNITS as u64 * 1280;
/// The most classic devices asked for their names after an inquiry, and
/// how long each has.
const MOST_NAMES: usize = 12;
const NAME_MS: u64 = 7000;

/// Looking for devices.
pub(super) struct Discovery {
    pub started: u64,
    /// The inquiry is still going.
    inquiry: bool,
    names: VecDeque<Address>,
    /// The device being asked its name, and since when.
    asking: Option<(Address, u64)>,
}

/// What the Low Energy scan is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scan {
    Off,
    /// Listening for paired devices, giving nothing away.
    Passive,
    /// Asking devices for more about themselves, from an address made up
    /// for this scan.
    Active,
}

impl Host {
    /// Looks for devices around, for about ten seconds (and then a little
    /// for names). They're in [`Host::around`] as they're heard.
    pub fn discover(&mut self) {
        if self.state != State::Ready || self.discovery.is_some() {
            return;
        }
        let classic = self.local.classic;
        self.discovery = Some(Discovery { started: self.now, inquiry: classic, names: VecDeque::new(), asking: None });
        if classic {
            // The general inquiry code, 0x9E8B33; as many answers as come.
            self.command(hci::INQUIRY, &[0x33, 0x8B, 0x9E, INQUIRY_UNITS, 0]);
        }
        self.update_scan();
    }

    pub fn discovering(&self) -> bool {
        self.discovery.is_some()
    }

    /// Stops looking.
    pub fn stop_discovering(&mut self) {
        let Some(discovery) = self.discovery.take() else { return };
        if discovery.inquiry {
            self.command(hci::INQUIRY_CANCEL, &[]);
        }
        if let Some((address, _)) = discovery.asking {
            self.command(hci::REMOTE_NAME_CANCEL, &address.0);
        }
        self.update_scan();
    }

    pub(super) fn discovery_tick(&mut self) {
        let now = self.now;
        let Some(discovery) = &mut self.discovery else { return };
        if let Some((address, since)) = discovery.asking
            && now - since > NAME_MS
        {
            discovery.asking = None;
            self.command(hci::REMOTE_NAME_CANCEL, &address.0);
        }
        self.discovery_next();
        self.update_scan();
    }

    /// Asks the next name, or finishes.
    fn discovery_next(&mut self) {
        let Some(discovery) = &mut self.discovery else { return };
        if discovery.inquiry || discovery.asking.is_some() {
            return;
        }
        if let Some(address) = discovery.names.pop_front() {
            discovery.asking = Some((address, self.now));
            let (repetition, clock) = self.around.find(address, Transport::Classic).map_or((1, 0), |f| (f.repetition, f.clock_offset));
            let mut parameters = address.0.to_vec();
            parameters.extend_from_slice(&[repetition, 0]);
            parameters.extend_from_slice(&clock_offset(clock));
            self.command(hci::REMOTE_NAME_REQUEST, &parameters);
        } else if self.now - discovery.started >= LOOK_MS {
            let started = discovery.started;
            self.discovery = None;
            // Devices from earlier looks that weren't heard this time are
            // gone.
            self.around.forget_before(started);
            let found = self.around.all().len();
            let input = self.around.all().iter().filter(|f| f.kind.is_input()).count();
            self.log(alloc::format!("Looked for devices: {found} around, {input} of them keyboards, mice and the like."));
        }
    }

    pub(super) fn inquired(&mut self, results: &[InquiryResult]) {
        for result in results {
            self.around.inquired(result, self.now);
        }
    }

    pub(super) fn inquiry_over(&mut self, status: u8) {
        if status != 0 {
            self.log(alloc::format!("The classic inquiry stopped ({status:#04x})."));
        }
        let Some(discovery) = &mut self.discovery else { return };
        if !discovery.inquiry {
            return;
        }
        discovery.inquiry = false;
        let nameless = self.around.sorted().into_iter().filter(|f| f.transport == Transport::Classic && f.name.is_empty() && f.seen >= discovery.started);
        discovery.names = nameless.map(|f| f.address).take(MOST_NAMES).collect();
        self.discovery_next();
    }

    /// The device asked its name gave it, or didn't.
    pub(super) fn name_over(&mut self, named: Option<(Address, &[u8])>) {
        if let Some((address, name)) = named {
            self.around.named(address, name);
        }
        if let Some(discovery) = &mut self.discovery {
            discovery.asking = None;
        }
        self.discovery_next();
    }

    pub(super) fn advertised(&mut self, reports: &[Advertisement]) {
        self.listened(reports);
        if self.scan == Scan::Active {
            for report in reports {
                self.around.advertised(report, self.now);
            }
        }
    }

    pub(super) fn scan_refused(&mut self, status: u8) {
        self.log(alloc::format!("The controller refused to scan ({status:#04x})."));
        self.scan = Scan::Off;
        self.scan_again = self.now + 10_000;
    }

    /// What the Low Energy scan should be doing now.
    fn wanted_scan(&self) -> Scan {
        if !self.local.low_energy || self.now < self.scan_again || self.connecting.is_some() {
            return Scan::Off;
        }
        match &self.discovery {
            Some(discovery) if self.now - discovery.started < LOOK_MS => Scan::Active,
            None if self.awaits(Transport::LowEnergy) => Scan::Passive,
            _ => Scan::Off,
        }
    }

    /// Starts, stops or changes the Low Energy scan to what it should be.
    pub(super) fn update_scan(&mut self) {
        self.update_page_scan();
        let wanted = self.wanted_scan();
        if wanted == self.scan || self.state != State::Ready {
            return;
        }
        if self.scan != Scan::Off {
            self.command(hci::LE_SET_SCAN_ENABLE, &[0, 0]);
        }
        self.scan = wanted;
        match wanted {
            Scan::Off => return,
            // Listening 30 ms in every 60, with every advertisement passed
            // on.
            Scan::Passive => {
                self.command(hci::LE_SET_SCAN_PARAMETERS, &[0, 0x60, 0, 0x30, 0, 0, 0]);
                self.command(hci::LE_SET_SCAN_ENABLE, &[1, 0]);
                return;
            }
            Scan::Active => {}
        }
        // Asking devices for more gives our address away: a made-up one,
        // new for each scan (non-resolvable: its top bits are 00).
        let mut address = [0u8; 6];
        (self.random)(&mut address);
        address[5] &= 0x3F;
        address[0] |= 1;
        address[1] &= 0xFE;
        self.command(hci::LE_SET_RANDOM_ADDRESS, &address);
        // Active, listening 30 ms in every 60 (the inquiry needs the radio
        // too), from the random address, to every device.
        self.command(hci::LE_SET_SCAN_PARAMETERS, &[1, 0x60, 0, 0x30, 0, 1, 0]);
        self.command(hci::LE_SET_SCAN_ENABLE, &[1, 1]);
    }
}

/// A clock offset as commands take it: bit 15 says it's known.
pub(super) fn clock_offset(offset: u16) -> [u8; 2] {
    if offset == 0 { [0, 0] } else { (offset | 0x8000).to_le_bytes() }
}
