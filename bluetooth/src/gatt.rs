//! Low Energy keyboards and mice: HID over GATT (the HID over GATT Profile
//! 1.0), on the Attribute Protocol (Core 5.4, volume 3, parts F and G). A
//! device is a table of numbered attributes. Its HID service has the report
//! descriptor, and an attribute for each report, which it sends by itself
//! once asked to.
//!
//! [`Gatt`] finds those and asks, with no I/O: packets go in, [`Action`]s
//! come out.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::bytes::Reader;
use crate::devices::HID_LOW_ENERGY;

// Packets: requests, and (one more) their answers.
const ERROR: u8 = 0x01;
const EXCHANGE_MTU: u8 = 0x02;
const FIND_INFORMATION: u8 = 0x04;
const FIND_BY_VALUE: u8 = 0x06;
const READ: u8 = 0x0A;
const READ_MORE: u8 = 0x0C;
const WRITE: u8 = 0x12;
const NOTIFY: u8 = 0x1B;
const INDICATE: u8 = 0x1D;
const CONFIRM: u8 = 0x1E;

/// "No such attribute", which ends every search; "not supported".
const NOT_FOUND: u8 = 0x0A;
const NOT_SUPPORTED: u8 = 0x06;

// Kinds of attribute.
const SERVICE: u16 = 0x2800;
const CHARACTERISTIC: u16 = 0x2803;
const SETTINGS: u16 = 0x2902;
const REPORT_REFERENCE: u16 = 0x2908;
const REPORT_MAP: u16 = 0x2A4B;
const REPORT: u16 = 0x2A4D;

/// The longest packet taken: any attribute (512 bytes) and its header.
const OUR_MTU: u16 = 517;
/// What every device takes.
const LEAST_MTU: u16 = 23;
/// The most HID services, attributes in one, reports in one, and bytes in
/// a report descriptor.
const MOST_SERVICES: usize = 4;
const MOST_ATTRIBUTES: usize = 400;
const MOST_REPORTS: usize = 32;
const MOST_DESCRIPTOR: usize = 2048;
/// How long a device has to answer.
const ANSWER_MS: u64 = 30_000;

/// A report a device sends: the attribute it's in, its number, and the
/// attribute that turns it on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Report {
    pub attribute: u16,
    pub id: u8,
    pub settings: u16,
}

/// One HID service (nearly every device has one).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Service {
    pub descriptor: Vec<u8>,
    pub reports: Vec<Report>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    Send(Vec<u8>),
    /// What it has, the reports turned on.
    Ready(Vec<Service>),
    /// What was known of it before isn't so any more, or it has nothing
    /// Genesis can use.
    Failed(&'static str),
    /// A report: of which service, its number, and it.
    Input { service: usize, id: u8, report: Vec<u8> },
}

/// What's being asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Mtu,
    /// HID services, from this attribute on.
    Services(u16),
    /// What attributes a service has, from this one on.
    Attributes(usize, u16),
    /// A service's report descriptor.
    Descriptor(usize),
    /// What a service's report is.
    Reference(usize, usize),
    /// Turning a report on.
    TurnOn(usize, usize),
    Done,
}

/// A service being looked through.
#[derive(Default)]
struct Found {
    first: u16,
    last: u16,
    /// Attributes and their kinds, in order.
    attributes: Vec<(u16, u16)>,
    map: u16,
    /// Reports, each with the attribute that says what it is.
    reports: Vec<(Report, u16)>,
    service: Service,
}

pub struct Gatt {
    now: u64,
    since: u64,
    stage: Stage,
    mtu: usize,
    found: Vec<Found>,
    actions: VecDeque<Action>,
}

impl Gatt {
    /// Looks through a device that's new.
    pub fn discover(now: u64) -> Gatt {
        let mut gatt = Gatt { now, since: now, stage: Stage::Mtu, mtu: LEAST_MTU as usize, found: Vec::new(), actions: VecDeque::new() };
        let [low, high] = OUR_MTU.to_le_bytes();
        gatt.ask(&[EXCHANGE_MTU, low, high]);
        gatt
    }

    /// A device whose services are known: only asks it to send its reports
    /// (which it should be doing, but not all remember).
    pub fn known(now: u64, services: &[Service]) -> Gatt {
        let found = services.iter().map(|service| Found { service: service.clone(), ..Found::default() }).collect();
        let mut gatt = Gatt { now, since: now, stage: Stage::Done, mtu: LEAST_MTU as usize, found, actions: VecDeque::new() };
        gatt.turn_on(0, 0);
        gatt
    }

    pub fn action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }

    pub fn tick(&mut self, now: u64) {
        self.now = now;
        if self.stage != Stage::Done && now - self.since > ANSWER_MS {
            self.fail("it stopped answering");
        }
    }

    fn ask(&mut self, packet: &[u8]) {
        self.since = self.now;
        self.actions.push_back(Action::Send(packet.to_vec()));
    }

    fn fail(&mut self, why: &'static str) {
        self.stage = Stage::Done;
        self.actions.push_back(Action::Failed(why));
    }

    /// A packet from the device.
    pub fn received(&mut self, packet: &[u8]) {
        let Some((&code, data)) = packet.split_first() else { return };
        match code {
            NOTIFY | INDICATE => {
                if code == INDICATE {
                    self.actions.push_back(Action::Send(Vec::from([CONFIRM])));
                }
                let mut r = Reader::new(data);
                let Some(attribute) = r.u16() else { return };
                let of = |found: &Found| found.service.reports.iter().find(|report| report.attribute == attribute).map(|report| report.id);
                if let Some((service, id)) = self.found.iter().enumerate().find_map(|(i, found)| Some((i, of(found)?))) {
                    self.actions.push_back(Action::Input { service, id, report: r.rest().to_vec() });
                }
            }
            // What it asks of this PC, which has nothing to offer (commands,
            // with bit 6, aren't answered).
            EXCHANGE_MTU => {
                let [low, high] = OUR_MTU.to_le_bytes();
                self.actions.push_back(Action::Send(Vec::from([EXCHANGE_MTU + 1, low, high])));
            }
            _ if code % 2 == 0 && code & 0x40 == 0 && code != CONFIRM => {
                let attribute = Reader::new(data).u16().unwrap_or(0).to_le_bytes();
                let why = if matches!(code, 0x04..=0x12) { NOT_FOUND } else { NOT_SUPPORTED };
                self.actions.push_back(Action::Send(Vec::from([ERROR, code, attribute[0], attribute[1], why])));
            }
            ERROR => {
                if let [asked, _, _, why] = *data
                    && asked == self.asked()
                {
                    self.refused(why);
                }
            }
            _ if code == self.asked() + 1 => {
                if self.answered(data).is_none() {
                    self.fail("its answers made no sense");
                }
            }
            _ => {}
        }
    }

    /// The request that's waiting for an answer.
    fn asked(&self) -> u8 {
        match self.stage {
            Stage::Mtu => EXCHANGE_MTU,
            Stage::Services(_) => FIND_BY_VALUE,
            Stage::Attributes(..) => FIND_INFORMATION,
            Stage::Descriptor(i) => {
                if self.found.get(i).is_some_and(|f| !f.service.descriptor.is_empty()) {
                    READ_MORE
                } else {
                    READ
                }
            }
            Stage::Reference(..) => READ,
            Stage::TurnOn(..) => WRITE,
            // (Nothing: no answer has this code less one.)
            Stage::Done => 0xFE,
        }
    }

    fn refused(&mut self, why: u8) {
        match self.stage {
            // It only takes the least.
            Stage::Mtu => self.services_from(1),
            Stage::Services(_) if why == NOT_FOUND => self.services_found(),
            Stage::Attributes(i, _) if why == NOT_FOUND => self.attributes_found(i),
            // The end was just past what's been read: "invalid offset", or
            // "not long".
            Stage::Descriptor(i) if self.asked() == READ_MORE && matches!(why, 0x07 | 0x0B) => self.descriptor_found(i),
            // (Not every report says which it is: number 0 then.)
            Stage::Reference(i, n) if why == NOT_FOUND => self.reference(i, n + 1),
            _ if matches!(why, 0x05 | 0x08 | 0x0F) => self.fail("it wants a safer connection than it can make"),
            _ => self.fail("it refused to say what it sends"),
        }
    }

    fn answered(&mut self, data: &[u8]) -> Option<()> {
        let mut r = Reader::new(data);
        match self.stage {
            Stage::Mtu => {
                self.mtu = r.u16()?.clamp(LEAST_MTU, OUR_MTU) as usize;
                self.services_from(1);
            }
            Stage::Services(from) => {
                let mut next = from;
                while !r.is_empty() {
                    let (first, last) = (r.u16()?, r.u16()?);
                    // In order, or it could go round for ever.
                    if first < next || last < first {
                        return None;
                    }
                    if self.found.len() < MOST_SERVICES {
                        self.found.push(Found { first, last, ..Found::default() });
                    }
                    next = last.checked_add(1).unwrap_or(0);
                    if next == 0 {
                        break;
                    }
                }
                if next == from {
                    return None;
                }
                if next == 0 || self.found.len() >= MOST_SERVICES { self.services_found() } else { self.services_from(next) }
            }
            Stage::Attributes(i, from) => {
                let format = r.u8()?;
                let mut next = from;
                let found = self.found.get_mut(i)?;
                while !r.is_empty() && next != 0 {
                    let attribute = r.u16()?;
                    // (2 has 16-byte kinds: none of HID's.)
                    let kind = match format {
                        1 => r.u16()?,
                        2 => r.take(16).map(|_| 0)?,
                        _ => return None,
                    };
                    if attribute < next || attribute > found.last || found.attributes.len() >= MOST_ATTRIBUTES {
                        return None;
                    }
                    found.attributes.push((attribute, kind));
                    next = attribute.checked_add(1).unwrap_or(0);
                }
                if next == from {
                    return None;
                }
                if next == 0 || next > found.last { self.attributes_found(i) } else { self.attributes(i, next) }
            }
            Stage::Descriptor(i) => {
                let mtu = self.mtu;
                let found = self.found.get_mut(i)?;
                found.service.descriptor.extend_from_slice(data);
                let read = found.service.descriptor.len();
                if read > MOST_DESCRIPTOR {
                    return None;
                }
                // A whole packet's worth: there may be more.
                if data.len() == mtu - 1 {
                    let ([a, b], [c, d]) = (found.map.to_le_bytes(), (read as u16).to_le_bytes());
                    self.ask(&[READ_MORE, a, b, c, d]);
                } else {
                    self.descriptor_found(i);
                }
            }
            Stage::Reference(i, n) => {
                let (id, kind) = (r.u8()?, r.u8()?);
                let (report, _) = self.found.get_mut(i)?.reports.get_mut(n)?;
                report.id = id;
                // 1 is input. (The others, for lights and settings, aren't
                // used.)
                if kind != 1 {
                    report.settings = 0;
                }
                self.reference(i, n + 1);
            }
            Stage::TurnOn(i, n) => self.turn_on(i, n + 1),
            Stage::Done => {}
        }
        Some(())
    }

    fn services_from(&mut self, from: u16) {
        self.stage = Stage::Services(from);
        let ([a, b], [c, d], [e, f]) = (from.to_le_bytes(), SERVICE.to_le_bytes(), HID_LOW_ENERGY.to_le_bytes());
        self.ask(&[FIND_BY_VALUE, a, b, 0xFF, 0xFF, c, d, e, f]);
    }

    fn services_found(&mut self) {
        match self.found.first().map(|f| f.first) {
            Some(first) => self.attributes(0, first),
            None => self.fail("it isn't a keyboard or mouse"),
        }
    }

    fn attributes(&mut self, i: usize, from: u16) {
        self.stage = Stage::Attributes(i, from);
        let last = self.found.get(i).map_or(0, |f| f.last);
        let ([a, b], [c, d]) = (from.to_le_bytes(), last.to_le_bytes());
        self.ask(&[FIND_INFORMATION, a, b, c, d]);
    }

    /// Which attributes matter: the descriptor's; and each report's own,
    /// its settings' and its reference's, which follow it up to the next
    /// characteristic.
    fn attributes_found(&mut self, i: usize) {
        if let Some(found) = self.found.get_mut(i) {
            let mut current: Option<(Report, u16)> = None;
            for &(attribute, kind) in found.attributes.iter().chain([(0, CHARACTERISTIC)].iter()) {
                match (kind, &mut current) {
                    (CHARACTERISTIC, _) => {
                        if let Some(report) = current.take_if(|(report, _)| report.settings != 0)
                            && found.reports.len() < MOST_REPORTS
                        {
                            found.reports.push(report);
                        }
                    }
                    (REPORT, _) => current = Some((Report { attribute, id: 0, settings: 0 }, 0)),
                    (REPORT_MAP, _) => found.map = attribute,
                    (SETTINGS, Some((report, _))) => report.settings = attribute,
                    (REPORT_REFERENCE, Some((_, reference))) => *reference = attribute,
                    _ => {}
                }
            }
            if found.map != 0 {
                self.stage = Stage::Descriptor(i);
                let [a, b] = found.map.to_le_bytes();
                return self.ask(&[READ, a, b]);
            }
        }
        self.descriptor_found(i);
    }

    fn descriptor_found(&mut self, i: usize) {
        self.reference(i, 0);
    }

    /// Asks which report the `n`th is, or goes on to the next service.
    fn reference(&mut self, i: usize, n: usize) {
        let Some(found) = self.found.get(i) else { return self.turn_on(0, 0) };
        match found.reports[n.min(found.reports.len())..].iter().position(|(_, reference)| *reference != 0) {
            Some(more) => {
                let n = n + more;
                let [a, b] = found.reports[n].1.to_le_bytes();
                self.stage = Stage::Reference(i, n);
                self.ask(&[READ, a, b]);
            }
            None => {
                let found = &mut self.found[i];
                found.service.reports = found.reports.iter().map(|(report, _)| *report).filter(|report| report.settings != 0).collect();
                match self.found.get(i + 1).map(|f| f.first) {
                    Some(first) => self.attributes(i + 1, first),
                    None => self.turn_on(0, 0),
                }
            }
        }
    }

    /// Asks for the `n`th report to be sent whenever there is one; when
    /// they all are, it's done.
    fn turn_on(&mut self, i: usize, n: usize) {
        let next = (i..self.found.len()).find_map(|at| {
            let n = if at == i { n } else { 0 };
            self.found[at].service.reports.get(n).map(|report| (at, n, report.settings))
        });
        if let Some((i, n, settings)) = next {
            self.stage = Stage::TurnOn(i, n);
            let [a, b] = settings.to_le_bytes();
            return self.ask(&[WRITE, a, b, 1, 0]);
        }
        let usable = self.found.iter().any(|f| !f.service.descriptor.is_empty() && !f.service.reports.is_empty());
        if !usable {
            return self.fail("it sends no reports");
        }
        self.stage = Stage::Done;
        let services = self.found.iter().map(|f| f.service.clone()).collect();
        self.actions.push_back(Action::Ready(services));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn sent(gatt: &mut Gatt) -> Vec<u8> {
        match gatt.action() {
            Some(Action::Send(packet)) => packet,
            other => panic!("{other:?}"),
        }
    }

    /// Answers each question as it should be asked, in order.
    fn follow(gatt: &mut Gatt, steps: &[(&[u8], &[u8])]) {
        for (asked, answer) in steps {
            assert_eq!(sent(gatt), *asked);
            gatt.received(answer);
        }
    }

    #[test]
    fn finds_a_mouse() {
        let mut gatt = Gatt::discover(0);
        let map: Vec<u8> = (0..30).collect();
        follow(
            &mut gatt,
            &[
                (&[0x02, 0x05, 0x02], &[0x03, 23, 0]),
                // One HID service, 0x10 to 0x1A; and no more.
                (&[0x06, 1, 0, 0xFF, 0xFF, 0x00, 0x28, 0x12, 0x18], &[0x07, 0x10, 0, 0x1A, 0]),
                (&[0x06, 0x1B, 0, 0xFF, 0xFF, 0x00, 0x28, 0x12, 0x18], &[0x01, 0x06, 0x1B, 0, 0x0A]),
                (&[0x04, 0x10, 0, 0x1A, 0], &[0x05, 1, 0x10, 0, 0x00, 0x28, 0x11, 0, 0x03, 0x28, 0x12, 0, 0x4B, 0x2A, 0x13, 0, 0x03, 0x28, 0x14, 0, 0x4D, 0x2A]),
                (&[0x04, 0x15, 0, 0x1A, 0], &[0x05, 1, 0x15, 0, 0x02, 0x29, 0x16, 0, 0x08, 0x29, 0x17, 0, 0x03, 0x28, 0x18, 0, 0x4D, 0x2A, 0x19, 0, 0x08, 0x29]),
                // A kind of its own (16 bytes long).
                (&[0x04, 0x1A, 0, 0x1A, 0], &[0x05, 2, 0x1A, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
                // The descriptor, in two reads.
                (&[0x0A, 0x12, 0], &[&[0x0B][..], &map[..22]].concat()),
                (&[0x0C, 0x12, 0, 22, 0], &[&[0x0D][..], &map[22..]].concat()),
                // The one report with settings: number 3, input.
                (&[0x0A, 0x16, 0], &[0x0B, 3, 1]),
                (&[0x12, 0x15, 0, 1, 0], &[0x13]),
            ],
        );
        let services = vec![Service { descriptor: map, reports: vec![Report { attribute: 0x14, id: 3, settings: 0x15 }] }];
        assert_eq!(gatt.action(), Some(Action::Ready(services.clone())));
        gatt.received(&[0x1B, 0x14, 0, 7, 8, 9]);
        assert_eq!(gatt.action(), Some(Action::Input { service: 0, id: 3, report: vec![7, 8, 9] }));
        gatt.received(&[0x1B, 0x12, 0, 7]);
        assert_eq!(gatt.action(), None);
        // Known from before: only turned on.
        let mut gatt = Gatt::known(0, &services);
        follow(&mut gatt, &[(&[0x12, 0x15, 0, 1, 0], &[0x13])]);
        assert_eq!(gatt.action(), Some(Action::Ready(services)));
    }

    #[test]
    fn what_a_device_asks() {
        let mut gatt = Gatt::discover(0);
        sent(&mut gatt);
        for (asks, answer) in [
            (&[0x02, 0x40, 0][..], &[0x03, 0x05, 0x02][..]),
            (&[0x10, 1, 0, 0xFF, 0xFF, 0x00, 0x28], &[0x01, 0x10, 1, 0, 0x0A]),
            (&[0x16, 1, 0], &[0x01, 0x16, 1, 0, 0x06]),
            (&[0x1D, 9, 0, 1], &[0x1E]),
            (&[0x0A], &[0x01, 0x0A, 0, 0, 0x0A]),
        ] {
            gatt.received(asks);
            assert_eq!(sent(&mut gatt), answer);
        }
        for quiet in [&[0x52, 1, 0, 5][..], &[0xD2, 1], &[0x1E], &[0x1B], &[]] {
            gatt.received(quiet);
            assert_eq!(gatt.action(), None);
        }
    }

    #[test]
    fn answers_that_go_nowhere() {
        // Services out of order, or going round.
        for wrong in [&[0x07, 0, 0, 5, 0][..], &[0x07, 9, 0, 5, 0], &[0x07], &[0x07, 1, 0], &[0x07, 5, 0, 9, 0, 4, 0, 12, 0]] {
            let mut gatt = Gatt::discover(0);
            sent(&mut gatt);
            gatt.received(&[0x03, 23, 0]);
            sent(&mut gatt);
            gatt.received(wrong);
            assert!(matches!(gatt.action(), Some(Action::Failed(_))), "{wrong:?}");
        }
        // Attributes that go backwards, or without end.
        for step in [0u16, 1] {
            let mut gatt = Gatt::discover(0);
            follow(
                &mut gatt,
                &[
                    (&[0x02, 0x05, 0x02], &[0x03, 23, 0]),
                    (&[0x06, 1, 0, 0xFF, 0xFF, 0x00, 0x28, 0x12, 0x18], &[0x07, 1, 0, 0xFF, 0xFF]),
                ],
            );
            let mut asked = 0;
            while let Some(Action::Send(packet)) = gatt.action() {
                let from = u16::from_le_bytes([packet[1], packet[2]]);
                let [low, high] = (if step == 0 { 1 } else { from }).to_le_bytes();
                gatt.received(&[0x05, 1, low, high, 0x03, 0x28]);
                asked += 1;
                assert!(asked <= MOST_ATTRIBUTES + 1);
            }
            assert!(asked == if step == 0 { 2 } else { MOST_ATTRIBUTES + 1 }, "{asked}");
        }
        // A descriptor without end.
        let mut gatt = Gatt::discover(0);
        follow(
            &mut gatt,
            &[
                (&[0x02, 0x05, 0x02], &[0x03, 0xFF, 0xFF]),
                (&[0x06, 1, 0, 0xFF, 0xFF, 0x00, 0x28, 0x12, 0x18], &[0x07, 1, 0, 0xFF, 0xFF]),
                (&[0x04, 1, 0, 0xFF, 0xFF], &[0x05, 1, 2, 0, 0x4B, 0x2A]),
                (&[0x04, 3, 0, 0xFF, 0xFF], &[0x01, 0x04, 3, 0, 0x0A]),
            ],
        );
        let asked = core::iter::from_fn(|| match gatt.action() {
            Some(Action::Send(packet)) => {
                gatt.received(&[&[packet[0] + 1][..], &[0; 516]].concat());
                Some(())
            }
            _ => None,
        });
        assert!(asked.count() < 10);
        // Silence.
        let mut gatt = Gatt::discover(0);
        sent(&mut gatt);
        gatt.tick(29_000);
        assert_eq!(gatt.action(), None);
        gatt.tick(31_000);
        assert!(matches!(gatt.action(), Some(Action::Failed(_))));
    }
}
