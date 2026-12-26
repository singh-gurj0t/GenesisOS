//! Keyboards and mice, once their connection is secure: a new one is asked
//! what its reports look like (`sdp` on classic, `gatt` on Low Energy), its
//! channels are opened, and what it sends is read (`input`) and passed on.

use alloc::vec::Vec;

use super::{Host, Output};
use crate::devices::Transport;
use crate::gatt::{self, Gatt, Service};
use crate::input::{Changed, Decoder};
use crate::l2cap;
use crate::sdp;

/// How long a new device has to be ready; one that came back may take its
/// time to open its channels, but not for ever.
const NEW_MS: u64 = 20_000;
const BACK_MS: u64 = 60_000;

/// On classic's channels, HIDP (the HID Profile 1.1, 3.1): "data: input
/// report", and "unplug" (forget me).
const INPUT: u8 = 0xA1;
const UNPLUG: u8 = 0x15;

pub(super) struct Hid {
    began: u64,
    new: bool,
    ready: bool,
    query: Option<(u16, sdp::Query)>,
    control: Option<u16>,
    interrupt: Option<u16>,
    gatt: Option<Gatt>,
    services: Vec<Service>,
    decoders: Vec<Decoder>,
}

impl Hid {
    fn know(&mut self, services: Vec<Service>) {
        self.decoders = services.iter().map(|service| Decoder::new(&service.descriptor)).collect();
        self.services = services;
    }

    /// It's gone: what was down is let go.
    pub fn let_go(&mut self) -> Vec<Changed> {
        self.decoders.iter_mut().map(Decoder::let_go).collect()
    }
}

impl Host {
    /// A connection has become secure: `services` are what's known of the
    /// device already (nothing, if it was just paired).
    pub(super) fn hid_start(&mut self, handle: u16, services: Vec<Service>) {
        let now = self.now;
        let Some(link) = self.link(handle) else { return };
        let new = services.is_empty();
        let mut hid = Hid {
            began: now,
            new,
            ready: false,
            query: None,
            control: None,
            interrupt: None,
            gatt: None,
            services: Vec::new(),
            decoders: Vec::new(),
        };
        match link.transport {
            Transport::LowEnergy => {
                hid.gatt = Some(if new { Gatt::discover(now) } else { Gatt::known(now, &services) });
            }
            // Its description first; then the channels.
            Transport::Classic if new => {
                if let Some(cid) = link.mux.open(l2cap::SDP) {
                    hid.query = Some((cid, sdp::Query::new().0));
                }
            }
            // The one that connected opens the channels.
            Transport::Classic if link.called => drop(link.mux.open(l2cap::HID_CONTROL)),
            Transport::Classic => {}
        }
        hid.know(services);
        link.hid = Some(hid);
        self.channels_asked(handle);
    }

    /// The channels asked for before the connection was secure.
    pub(super) fn channels_asked(&mut self, handle: u16) {
        for (cid, psm) in self.link(handle).map(|l| l.mux.asked()).unwrap_or_default() {
            self.channel_asked(handle, cid, psm);
        }
    }

    /// The device asks for a channel: a paired one gets HID's two, once
    /// it's shown to be itself.
    pub(super) fn channel_asked(&mut self, handle: u16, cid: u16, psm: u16) {
        let Some(link) = self.link(handle) else { return };
        match (link.guard.secure, &mut link.hid) {
            (true, Some(hid)) => {
                let slot = if psm == l2cap::HID_CONTROL { &mut hid.control } else { &mut hid.interrupt };
                *slot = Some(cid);
                link.mux.accept(cid);
            }
            _ if link.guard.is_waiting() => link.mux.hold(cid),
            _ => link.mux.refuse(cid, l2cap::SECURITY_BLOCK),
        }
    }

    pub(super) fn channel_opened(&mut self, handle: u16, cid: u16, psm: u16) {
        let Some(link) = self.link(handle) else { return };
        let Some(hid) = &mut link.hid else { return };
        match psm {
            l2cap::SDP => {
                let (query, ask) = sdp::Query::new();
                hid.query = Some((cid, query));
                link.mux.send(cid, &ask);
            }
            l2cap::HID_CONTROL => {
                hid.control = Some(cid);
                if link.called && hid.interrupt.is_none() {
                    hid.interrupt = link.mux.open(l2cap::HID_INTERRUPT);
                }
            }
            _ => {
                hid.interrupt = Some(cid);
                if hid.control.is_some() {
                    self.hid_ready(handle);
                }
            }
        }
    }

    pub(super) fn channel_closed(&mut self, handle: u16, cid: u16) {
        let Some(link) = self.link(handle) else { return };
        let Some(hid) = &mut link.hid else { return };
        if hid.query.as_ref().is_some_and(|(of, _)| *of == cid) {
            // (If it had answered, this would be over.)
            self.hid_failed(handle, "it wouldn't say what it sends");
        } else if hid.control == Some(cid) || hid.interrupt == Some(cid) {
            // Either's end is the end of both (HID Profile, 5.2.2).
            self.hid_failed(handle, "it closed its channels");
        }
    }

    pub(super) fn channel_data(&mut self, handle: u16, cid: u16, payload: &[u8]) {
        let Some(link) = self.link(handle) else { return };
        // Nothing counts from a connection that isn't secure.
        if !link.guard.secure {
            return;
        }
        let Some(hid) = &mut link.hid else { return };
        if cid == l2cap::ATTRIBUTES {
            if let Some(gatt) = &mut hid.gatt {
                gatt.received(payload);
            }
            return self.gatt_moved(handle);
        }
        if let Some((of, query)) = &mut hid.query
            && *of == cid
        {
            match query.received(payload) {
                Some(sdp::Next::Ask(ask)) => drop(link.mux.send(cid, &ask)),
                Some(sdp::Next::Found(descriptor)) => {
                    hid.query = None;
                    hid.know(Vec::from([Service { descriptor, reports: Vec::new() }]));
                    link.mux.close(cid);
                    // (Unless it's opened its own meanwhile.)
                    if hid.control.is_none() {
                        hid.control = link.mux.open(l2cap::HID_CONTROL);
                    }
                }
                Some(sdp::Next::Nothing) => self.hid_failed(handle, "it didn't say what it sends"),
                None => {}
            }
        } else if hid.interrupt == Some(cid) {
            if let Some((&INPUT, report)) = payload.split_first()
                && let Some(decoder) = hid.decoders.first()
            {
                let (id, report) = match report.split_first() {
                    Some((&id, report)) if decoder.numbered => (id, report),
                    _ => (0, report),
                };
                self.reported(handle, 0, id, report);
            }
        } else if hid.control == Some(cid) && payload.first() == Some(&UNPLUG) {
            self.hid_failed(handle, "it let this PC go");
        }
    }

    /// Does what the Low Energy side wants done.
    fn gatt_moved(&mut self, handle: u16) {
        while let Some(action) = self.link(handle).and_then(|l| l.hid.as_mut()?.gatt.as_mut()?.action()) {
            match action {
                gatt::Action::Send(packet) => {
                    if let Some(link) = self.link(handle) {
                        link.mux.send(l2cap::ATTRIBUTES, &packet);
                    }
                }
                gatt::Action::Ready(services) => {
                    if let Some(hid) = self.link(handle).and_then(|l| l.hid.as_mut())
                        && hid.new
                    {
                        hid.know(services);
                    }
                    self.hid_ready(handle);
                }
                gatt::Action::Failed(why) => {
                    // What's known of it may be out of date: from the start,
                    // once.
                    let now = self.now;
                    match self.link(handle).and_then(|l| l.hid.as_mut()) {
                        Some(hid) if !hid.new && !hid.ready => {
                            hid.new = true;
                            hid.gatt = Some(Gatt::discover(now));
                        }
                        _ => self.hid_failed(handle, why),
                    }
                }
                gatt::Action::Input { service, id, report } => self.reported(handle, service, id, &report),
            }
        }
    }

    /// It's all set up: from now on it's only reports.
    fn hid_ready(&mut self, handle: u16) {
        let Some(link) = self.link(handle) else { return };
        let Some(hid) = &mut link.hid else { return };
        if hid.ready || hid.decoders.is_empty() {
            return;
        }
        hid.ready = true;
        let (new, services) = (hid.new, hid.services.clone());
        self.usable(handle, new.then_some(services));
    }

    fn hid_failed(&mut self, handle: u16, why: &str) {
        self.link_failed(handle, why);
    }

    /// A report from a secure connection.
    fn reported(&mut self, handle: u16, service: usize, id: u8, report: &[u8]) {
        let changed = self.link(handle).and_then(|l| l.hid.as_mut()?.decoders.get_mut(service)).map(|decoder| decoder.read(id, report));
        if let Some(changed) = changed {
            self.pass_on(handle, changed);
        }
    }

    /// Passes on what a device's report changed: its keys only if it may
    /// type.
    fn pass_on(&mut self, handle: u16, changed: Changed) {
        if let Some(report) = changed.keys
            && self.may_type(handle)
        {
            self.output.push_back(Output::Keys { device: handle, report });
        }
        if let Some(movement) = changed.movement {
            self.output.push_back(Output::Moved(movement));
        }
    }

    pub(super) fn hid_tick(&mut self, handle: u16) {
        let now = self.now;
        let Some(link) = self.link(handle) else { return };
        let Some(hid) = &mut link.hid else { return };
        if let Some(gatt) = &mut hid.gatt {
            gatt.tick(now);
        }
        let most = if hid.new { NEW_MS } else { BACK_MS };
        if !hid.ready && now - hid.began > most {
            return self.hid_failed(handle, "it took too long to get ready");
        }
        self.gatt_moved(handle);
    }
}
