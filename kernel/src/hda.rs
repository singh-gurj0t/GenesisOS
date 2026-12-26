//! Intel High Definition Audio: the sound hardware in nearly every PC made
//! since 2004 (and the one QEMU emulates).
//!
//! The controller talks to one or more codecs (the chips with the
//! converters, amplifiers and jacks) through two rings in memory: commands
//! ("verbs") go out on the CORB and answers come back on the RIRB. Each
//! codec is a little graph of "widgets": converters (DACs) that turn
//! samples into sound, mixers and selectors, and pins (the jacks and
//! speakers). To play, we find each output pin's path back to a DAC, power
//! it all up, unmute it, and point the DACs at one output stream. The
//! stream then plays from a ring of pages, round and round, by DMA; the
//! mixer in `audio` keeps writing just ahead of where it's playing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

use crate::{interrupts, memory, pci, scheduler};

// Controller registers.
const GCAP: u64 = 0x00;
const GCTL: u64 = 0x08;
const STATESTS: u64 = 0x0E;
const INTCTL: u64 = 0x20;
const CORBLBASE: u64 = 0x40;
const CORBUBASE: u64 = 0x44;
const CORBWP: u64 = 0x48;
const CORBRP: u64 = 0x4A;
const CORBCTL: u64 = 0x4C;
const CORBSIZE: u64 = 0x4E;
const RIRBLBASE: u64 = 0x50;
const RIRBUBASE: u64 = 0x54;
const RIRBWP: u64 = 0x58;
const RINTCNT: u64 = 0x5A;
const RIRBCTL: u64 = 0x5C;
const RIRBSTS: u64 = 0x5D;
const RIRBSIZE: u64 = 0x5E;
const STREAMS: u64 = 0x80;
const STREAM_SIZE: u64 = 0x20;
// Stream descriptor registers.
const SD_CTL: u64 = 0x00;
const SD_LPIB: u64 = 0x04;
const SD_CBL: u64 = 0x08;
const SD_LVI: u64 = 0x0C;
const SD_FMT: u64 = 0x12;
const SD_BDPL: u64 = 0x18;
const SD_BDPU: u64 = 0x1C;

// Verbs and parameters.
const GET_PARAMETER: u32 = 0xF00;
const GET_CONNECTIONS: u32 = 0xF02;
const GET_CONFIG: u32 = 0xF1C;
const SET_CONNECTION: u32 = 0x701;
const SET_POWER: u32 = 0x705;
const GET_POWER: u32 = 0xF05;
const SET_STREAM: u32 = 0x706;
const SET_PIN_CONTROL: u32 = 0x707;
const SET_EAPD: u32 = 0x70C;
const SET_FORMAT: u32 = 0x2; // a 4-bit verb with a 16-bit payload
const SET_AMP: u32 = 0x3; // likewise
// Realtek codecs' processing coefficients, on their vendor widget.
const SET_COEF_INDEX: u32 = 0x5; // a 4-bit verb with a 16-bit payload
const SET_PROC_COEF: u32 = 0x4; // likewise
const GET_PROC_COEF: u32 = 0xC00;
const REALTEK_COEF_NODE: u8 = 0x20;

/// Laptops whose mute key's light is a bit in their Realtek codec's
/// coefficients, by the controller's PCI subsystem and the codec: as Linux
/// knows them (ALC245_FIXUP_HP_MUTE_LED_COEFBIT: coefficient 0x0B, bits 2
/// and 3: 2 when muted, 1 when not).
const MUTE_LIGHTS: [(u32, u32, MuteLight); 1] = [
    // HP Victus 15-fa0xxx (board 8A4F), with an ALC245.
    (0x103C_8A4F, 0x10EC_0245, MuteLight { codec: 0, index: 0x0B, mask: 3 << 2, on: 2 << 2, off: 1 << 2 }),
];

/// A mute light in a codec's coefficients: which codec, which coefficient,
/// and its bits when muted and when not.
#[derive(Clone, Copy)]
struct MuteLight {
    codec: u8,
    index: u16,
    mask: u16,
    on: u16,
    off: u16,
}
const VENDOR: u32 = 0x00;
const SUB_NODES: u32 = 0x04;
const FUNCTION_TYPE: u32 = 0x05;
const WIDGET_CAPS: u32 = 0x09;
const PIN_CAPS: u32 = 0x0C;
const CONNECTION_LENGTH: u32 = 0x0E;
/// The power states a node supports; bit 31 is EPSS (it reaches them fast).
const POWER_STATES: u32 = 0x0F;
const OUT_AMP_CAPS: u32 = 0x12;

const OUTPUT: u32 = 0;
const MIXER: u32 = 2;
const SELECTOR: u32 = 3;
const PIN: u32 = 4;

/// 48 kHz, 16 bits, two channels.
const FORMAT: u16 = 0x0011;
const STREAM_TAG: u32 = 1;
/// The ring the stream plays round: this many pages (340 ms).
pub const RING_PAGES: usize = 16;
pub const RING_BYTES: usize = RING_PAGES * 4096;

struct Widget {
    nid: u8,
    kind: u32,
    caps: u32,
    pin_caps: u32,
    config: u32,
    connections: Vec<u8>,
}

pub struct Hda {
    base: u64,
    corb: u64,
    rirb: u64,
    corb_entries: u16,
    rirb_entries: u16,
    corb_write: u16,
    rirb_read: u16,
    stream: u64,
    /// The ring's pages, in order, and the list describing them.
    pub ring: Vec<u64>,
    bdl: u64,
    /// What was found, for the boot log.
    pub description: String,
    /// Who made the controller (its PCI vendor).
    pub vendor: u16,
    /// The mute key's light, if this laptop's is the codec's to set.
    mute_light: Option<MuteLight>,
    /// The codec playing and its audio function group, and every verb
    /// that set its path up (codec, node, verb), to send again when it
    /// comes back from D3 (see `codec_to_d0`).
    afg: Option<(u8, u8)>,
    path: Vec<(u8, u8, u32)>,
    /// What the mute key's light was last set to, to set again after D3.
    muted: Option<bool>,
}

fn read8(address: u64) -> u8 {
    unsafe { (address as *const u8).read_volatile() }
}
fn read16(address: u64) -> u16 {
    unsafe { (address as *const u16).read_volatile() }
}
fn read32(address: u64) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}
fn write8(address: u64, value: u8) {
    unsafe { (address as *mut u8).write_volatile(value) }
}
fn write16(address: u64, value: u16) {
    unsafe { (address as *mut u16).write_volatile(value) }
}
fn write32(address: u64, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// Waits up to `ms` milliseconds for `done`.
fn wait(ms: u64, done: impl Fn() -> bool) -> bool {
    let until = interrupts::ticks() + ms * interrupts::TIMER_HZ / 1000 + 1;
    while interrupts::ticks() < until {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

/// The largest ring a CORBSIZE/RIRBSIZE register offers: (entries, code).
fn ring_size(register: u8) -> (u16, u8) {
    match register >> 4 {
        caps if caps & 4 != 0 => (256, 2),
        caps if caps & 2 != 0 => (16, 1),
        _ => (2, 0),
    }
}

impl Hda {
    /// Sets up the controller and a codec on it for playing: the first
    /// with speakers, headphones or a line out if `analog_only`, else the
    /// first that plays at all (HDMI, say). Returns `None` if there's
    /// nothing to play through, leaving the controller reset.
    pub fn init(controller: &pci::Device, analog_only: bool) -> Option<Hda> {
        if controller.vendor == 0x8086 {
            // Firmware can leave Intel's audio asleep; and its traffic
            // class must be 0 (TCSEL), as other systems set it, or the
            // sound can stutter or stay silent.
            controller.power_on();
            controller.write(0x44, controller.read(0x44) & !0x07);
        }
        let registers = controller.bar(0)?;
        controller.enable_memory_and_dma();
        let base = memory::map_device_memory(registers, 0x4000)?;

        // Reset the controller, then give the codecs time to wake.
        write32(base + GCTL, read32(base + GCTL) & !1);
        wait(100, || read32(base + GCTL) & 1 == 0);
        write32(base + GCTL, read32(base + GCTL) | 1);
        if !wait(100, || read32(base + GCTL) & 1 == 1) {
            return None;
        }
        scheduler::sleep(2);
        let codecs = read16(base + STATESTS);
        if codecs & 0x7FFF == 0 {
            return None;
        }
        write32(base + INTCTL, 0);

        let mut hda = Hda {
            base,
            corb: memory::allocate_zeroed_frame()?,
            rirb: memory::allocate_zeroed_frame()?,
            corb_entries: 0,
            rirb_entries: 0,
            corb_write: 0,
            rirb_read: 0,
            stream: 0,
            ring: Vec::new(),
            bdl: 0,
            description: String::new(),
            vendor: controller.vendor,
            mute_light: None,
            afg: None,
            path: Vec::new(),
            muted: None,
        };
        hda.start_rings();
        let playing = (0..15u8).filter(|bit| codecs & (1 << bit) != 0).find(|&codec| hda.setup_codec(codec, analog_only).is_some());
        let Some(codec) = playing else {
            hda.shut_down();
            return None;
        };
        if hda.start_stream().is_none() {
            hda.shut_down();
            return None;
        }
        // (The subsystem register holds the vendor in its low half.)
        let subsystem = controller.read(0x2C).rotate_left(16);
        let codec_id = hda.parameter(codec, 0, VENDOR);
        if let Some(&(_, _, light)) = MUTE_LIGHTS.iter().find(|&&(board, chip, _)| board == subsystem && chip == codec_id) {
            hda.mute_light = Some(MuteLight { codec, ..light });
            hda.description.push_str(", and the mute key's light");
        }
        Some(hda)
    }

    /// Stops the controller (and so everything it was reading and writing
    /// in memory), and frees that memory: for one that won't be used.
    fn shut_down(&mut self) {
        write8(self.base + CORBCTL, 0);
        write8(self.base + RIRBCTL, 0);
        write32(self.base + GCTL, read32(self.base + GCTL) & !1);
        wait(100, || read32(self.base + GCTL) & 1 == 0);
        for frame in [self.corb, self.rirb, self.bdl].into_iter().chain(self.ring.drain(..)) {
            if frame != 0 {
                memory::free_frame(frame);
            }
        }
        (self.corb, self.rirb, self.bdl) = (0, 0, 0);
    }

    fn start_rings(&mut self) {
        let base = self.base;
        // The command ring.
        write8(base + CORBCTL, 0);
        wait(10, || read8(base + CORBCTL) & 2 == 0);
        let (entries, code) = ring_size(read8(base + CORBSIZE));
        self.corb_entries = entries;
        write8(base + CORBSIZE, (read8(base + CORBSIZE) & !3) | code);
        write32(base + CORBLBASE, self.corb as u32);
        write32(base + CORBUBASE, (self.corb >> 32) as u32);
        write16(base + CORBWP, 0);
        // Reset the read pointer (some controllers never show the bit).
        write16(base + CORBRP, 0x8000);
        wait(10, || read16(base + CORBRP) & 0x8000 != 0);
        write16(base + CORBRP, 0);
        wait(10, || read16(base + CORBRP) & 0x8000 == 0);
        write8(base + CORBCTL, 2);

        // The answer ring.
        write8(base + RIRBCTL, 0);
        wait(10, || read8(base + RIRBCTL) & 2 == 0);
        let (entries, code) = ring_size(read8(base + RIRBSIZE));
        self.rirb_entries = entries;
        write8(base + RIRBSIZE, (read8(base + RIRBSIZE) & !3) | code);
        write32(base + RIRBLBASE, self.rirb as u32);
        write32(base + RIRBUBASE, (self.rirb >> 32) as u32);
        write16(base + RIRBWP, 0x8000);
        write16(base + RINTCNT, 0xFF);
        write8(base + RIRBCTL, 2);
        (self.corb_write, self.rirb_read) = (0, 0);
    }

    /// Sends a verb and waits for the codec's answer.
    fn command(&mut self, codec: u8, node: u8, verb: u32) -> Option<u32> {
        let entry = (codec as u32) << 28 | (node as u32) << 20 | (verb & 0xF_FFFF);
        self.corb_write = (self.corb_write + 1) % self.corb_entries;
        let slot = memory::phys_to_virt(self.corb) + self.corb_write as u64 * 4;
        write32(slot, entry);
        fence(Ordering::SeqCst);
        write16(self.base + CORBWP, self.corb_write);
        loop {
            let base = self.base;
            let (read, entries) = (self.rirb_read, self.rirb_entries);
            if !wait(50, || read16(base + RIRBWP) % entries != read) {
                return None;
            }
            self.rirb_read = (self.rirb_read + 1) % self.rirb_entries;
            let slot = memory::phys_to_virt(self.rirb) + self.rirb_read as u64 * 8;
            let (response, extra) = (read32(slot), read32(slot + 4));
            // Acknowledge it: some controllers (QEMU's) hold further answers
            // back until the count of answers is cleared.
            write8(self.base + RIRBSTS, 0x05);
            // Unsolicited answers (a jack plugged in, say) aren't ours.
            if extra & 0x10 == 0 {
                return Some(response);
            }
        }
    }

    /// A 12-bit verb with an 8-bit payload.
    fn verb(&mut self, codec: u8, node: u8, verb: u32, payload: u32) -> Option<u32> {
        self.command(codec, node, verb << 8 | (payload & 0xFF))
    }

    /// A 4-bit verb with a 16-bit payload.
    fn verb16(&mut self, codec: u8, node: u8, verb: u32, payload: u32) -> Option<u32> {
        self.command(codec, node, verb << 16 | (payload & 0xFFFF))
    }

    /// Lights the mute key's light, or puts it out, if it's the codec's to
    /// set: reads the coefficient, changes its bits and writes it back, as
    /// Linux's `alc_update_coef_idx` does.
    pub fn show_muted(&mut self, muted: bool) {
        let Some(light) = self.mute_light else { return };
        self.muted = Some(muted);
        let (codec, node) = (light.codec, REALTEK_COEF_NODE);
        self.verb16(codec, node, SET_COEF_INDEX, light.index as u32);
        let Some(value) = self.verb(codec, node, GET_PROC_COEF, 0) else { return };
        let value = (value & !(light.mask as u32)) | if muted { light.on } else { light.off } as u32;
        self.verb16(codec, node, SET_COEF_INDEX, light.index as u32);
        self.verb16(codec, node, SET_PROC_COEF, value);
    }

    /// A verb that sets the path up: sent, and kept to send again.
    fn path_verb(&mut self, codec: u8, node: u8, verb: u32) -> Option<u32> {
        self.path.push((codec, node, verb));
        self.command(codec, node, verb)
    }

    /// Puts the codec into D3 (asleep) while nothing plays, as Linux's
    /// `hda_set_power_state` does: its pins' outputs and external amps
    /// (EAPD) off first, then the wait Linux gives against a click (10 ms
    /// on a codec with EPSS, else 100 ms), then its audio function group,
    /// whose widgets follow it. The controller stays on. For the mixer
    /// thread, once it has stopped its stream; it takes 10-100 ms.
    pub fn codec_to_d3(&mut self) {
        let Some((codec, afg)) = self.afg else { return };
        let pins: Vec<(u8, u8, u32)> = self.path.iter().copied().filter(|&(_, _, verb)| verb >> 8 == SET_PIN_CONTROL || verb >> 8 == SET_EAPD).collect();
        for (codec, node, verb) in pins {
            self.command(codec, node, verb & !0xFF);
        }
        let fast = self.parameter(codec, afg, POWER_STATES) & (1 << 31) != 0;
        scheduler::sleep(if fast { 10 } else { 100 });
        self.verb(codec, afg, SET_POWER, 3);
    }

    /// Brings the codec back to D0 and waits until it says it's there (it
    /// reports its actual state in bits 4-7 of GET_POWER), at most 500 ms,
    /// then sends every verb of its path again (a codec may forget its
    /// settings in D3, as Linux's resume assumes). Returns how many
    /// milliseconds that took: the first sound waits that long (a few ms
    /// on most codecs). For the mixer thread, before it restarts its
    /// stream.
    pub fn codec_to_d0(&mut self) -> u64 {
        let Some((codec, afg)) = self.afg else { return 0 };
        let started = crate::interrupts::ticks();
        self.verb(codec, afg, SET_POWER, 0);
        for _ in 0..500 {
            match self.verb(codec, afg, GET_POWER, 0) {
                Some(state) if (state >> 4) & 0xF == 0 => break,
                // (Bit 8: it couldn't. Linux asks again.)
                Some(state) if state & (1 << 8) != 0 => {
                    self.verb(codec, afg, SET_POWER, 0);
                }
                _ => {}
            }
            scheduler::sleep(1);
        }
        for (codec, node, verb) in self.path.clone() {
            self.command(codec, node, verb);
        }
        if let Some(muted) = self.muted {
            self.show_muted(muted);
        }
        (crate::interrupts::ticks() - started) * 1000 / crate::interrupts::TIMER_HZ
    }

    fn parameter(&mut self, codec: u8, node: u8, parameter: u32) -> u32 {
        self.verb(codec, node, GET_PARAMETER, parameter).unwrap_or(0)
    }

    fn sub_nodes(&mut self, codec: u8, node: u8) -> core::ops::Range<u8> {
        let value = self.parameter(codec, node, SUB_NODES);
        let (start, count) = ((value >> 16) as u8, value as u8);
        start..start.saturating_add(count)
    }

    fn connections(&mut self, codec: u8, node: u8) -> Vec<u8> {
        let info = self.parameter(codec, node, CONNECTION_LENGTH);
        let (length, long) = ((info & 0x7F) as u8, info & 0x80 != 0);
        let per_answer = if long { 2 } else { 4 };
        let mut list: Vec<u8> = Vec::new();
        let mut index = 0;
        while index < length {
            let answer = self.verb(codec, node, GET_CONNECTIONS, index as u32).unwrap_or(0);
            for i in 0..per_answer {
                if index + i >= length {
                    break;
                }
                let (entry, range) = if long {
                    ((answer >> (16 * i)) & 0x7FFF, answer >> (16 * i) & 0x8000 != 0)
                } else {
                    ((answer >> (8 * i)) & 0x7F, answer >> (8 * i) & 0x80 != 0)
                };
                // A range entry stands for everything since the last one.
                if range && let Some(&last) = list.last() {
                    list.extend(last + 1..=entry as u8);
                } else {
                    list.push(entry as u8);
                }
            }
            index += per_answer;
        }
        list
    }

    fn setup_codec(&mut self, codec: u8, analog_only: bool) -> Option<()> {
        let vendor = self.parameter(codec, 0, VENDOR);

        let afg = self.sub_nodes(codec, 0).find(|&node| self.parameter(codec, node, FUNCTION_TYPE) & 0xFF == 1)?;
        self.verb(codec, afg, SET_POWER, 0);
        self.path.clear();
        let default_amp = self.parameter(codec, afg, OUT_AMP_CAPS);
        let mut widgets = Vec::new();
        for nid in self.sub_nodes(codec, afg) {
            let caps = self.parameter(codec, nid, WIDGET_CAPS);
            let kind = (caps >> 20) & 0xF;
            let (pin_caps, config) = if kind == PIN {
                (self.parameter(codec, nid, PIN_CAPS), self.verb(codec, nid, GET_CONFIG, 0).unwrap_or(0))
            } else {
                (0, 0)
            };
            let connections = if caps & (1 << 8) != 0 { self.connections(codec, nid) } else { Vec::new() };
            widgets.push(Widget { nid, kind, caps, pin_caps, config, connections });
        }


        // Pins that can play: speakers, headphones and line outs that are
        // actually wired to something (not HDMI or DisplayPort ones).
        let device = |w: &Widget| (w.config >> 20) & 0xF;
        let connected = |w: &Widget| w.config >> 30 != 1;
        let digital = |w: &Widget| w.pin_caps & (1 << 7 | 1 << 24) != 0;
        let mut pins: Vec<&Widget> = widgets
            .iter()
            .filter(|w| w.kind == PIN && w.pin_caps & (1 << 4) != 0 && connected(w) && matches!(device(w), 0..=2) && !digital(w))
            .collect();
        if pins.is_empty() && !analog_only {
            pins = widgets.iter().filter(|w| w.kind == PIN && w.pin_caps & (1 << 4) != 0).collect();
        }
        let mut used = Vec::new();
        let mut paths = Vec::new();
        for pin in &pins {
            if let Some(path) = find_path(&widgets, pin.nid, &mut Vec::new()) {
                paths.push(path);
                used.push(match device(pin) {
                    1 => "speaker",
                    2 => "headphones",
                    _ => "line out",
                });
            }
        }
        if paths.is_empty() {
            return None;
        }
        for path in &paths {
            for &(nid, index) in path {
                let Some(widget) = widgets.iter().find(|w| w.nid == nid) else { continue };
                self.path_verb(codec, nid, SET_POWER << 8);
                if matches!(widget.kind, PIN | SELECTOR) && widget.connections.len() > 1 {
                    self.path_verb(codec, nid, SET_CONNECTION << 8 | index as u32);
                }
                // Unmute at 0 dB: the output amp, and a mixer's input from
                // the next widget along.
                let amp_caps = if widget.caps & (1 << 3) != 0 { self.parameter(codec, nid, OUT_AMP_CAPS) } else { default_amp };
                let gain = amp_caps & 0x7F;
                if widget.caps & (1 << 2) != 0 {
                    self.path_verb(codec, nid, SET_AMP << 16 | 0xB000 | gain);
                }
                if widget.kind == MIXER && widget.caps & (1 << 1) != 0 {
                    self.path_verb(codec, nid, SET_AMP << 16 | 0x7000 | (index as u32) << 8 | gain);
                }
                match widget.kind {
                    PIN => {
                        let headphones = device(widget) == 2 && widget.pin_caps & (1 << 3) != 0;
                        self.path_verb(codec, nid, SET_PIN_CONTROL << 8 | if headphones { 0xC0 } else { 0x40 });
                        if widget.pin_caps & (1 << 16) != 0 {
                            self.path_verb(codec, nid, SET_EAPD << 8 | 0x02);
                        }
                    }
                    OUTPUT => {
                        self.path_verb(codec, nid, SET_STREAM << 8 | STREAM_TAG << 4);
                        self.path_verb(codec, nid, SET_FORMAT << 16 | FORMAT as u32);
                    }
                    _ => {}
                }
            }
        }
        used.dedup();
        self.description = format!("codec {:04x}:{:04x}, playing through the {}", vendor >> 16, vendor & 0xFFFF, used.join(" and "));
        self.afg = Some((codec, afg));
        Some(())
    }

    fn start_stream(&mut self) -> Option<()> {
        let gcap = read16(self.base + GCAP);
        let (inputs, outputs) = (((gcap >> 8) & 0xF) as u64, ((gcap >> 12) & 0xF) as u64);
        if outputs == 0 {
            return None;
        }
        let sd = self.base + STREAMS + inputs * STREAM_SIZE;
        self.stream = sd;

        // The ring, page by page, described by a buffer descriptor list.
        let bdl = memory::allocate_zeroed_frame()?;
        self.bdl = bdl;
        for i in 0..RING_PAGES {
            let page = memory::allocate_zeroed_frame()?;
            self.ring.push(page);
            let entry = memory::phys_to_virt(bdl) + i as u64 * 16;
            unsafe {
                (entry as *mut u64).write_volatile(page);
                ((entry + 8) as *mut u32).write_volatile(4096);
                ((entry + 12) as *mut u32).write_volatile(0);
            }
        }
        self.restart_stream();
        Some(())
    }

    /// Has the card stop playing: it reads the ring no more.
    pub fn stop_stream(&mut self) {
        let sd = self.stream;
        write8(sd + SD_CTL, read8(sd + SD_CTL) & !2);
        wait(10, || read8(sd + SD_CTL) & 2 == 0);
    }

    /// Has the card play the ring from its start, all silence by now.
    pub fn restart_stream(&mut self) {
        let (sd, bdl) = (self.stream, self.bdl);
        for &page in &self.ring {
            unsafe { (memory::phys_to_virt(page) as *mut u8).write_bytes(0, 4096) };
        }
        // Reset the stream.
        write8(sd + SD_CTL, read8(sd + SD_CTL) | 1);
        wait(10, || read8(sd + SD_CTL) & 1 == 1);
        write8(sd + SD_CTL, read8(sd + SD_CTL) & !1);
        wait(10, || read8(sd + SD_CTL) & 1 == 0);
        write32(sd + SD_BDPL, bdl as u32);
        write32(sd + SD_BDPU, (bdl >> 32) as u32);
        write32(sd + SD_CBL, RING_BYTES as u32);
        write16(sd + SD_LVI, RING_PAGES as u16 - 1);
        write16(sd + SD_FMT, FORMAT);
        let control = read32(sd + SD_CTL) & 0x00FF_FFFF;
        write32(sd + SD_CTL, (control & !(0xF << 20)) | STREAM_TAG << 20);
        fence(Ordering::SeqCst);
        write8(sd + SD_CTL, read8(sd + SD_CTL) | 2);
    }

    /// Where in the ring the hardware is playing now, in bytes.
    pub fn position(&self) -> usize {
        read32(self.stream + SD_LPIB) as usize % RING_BYTES
    }
}

/// A path from widget `nid` back to a DAC: each widget along the way and
/// which of its connections leads on.
fn find_path(widgets: &[Widget], nid: u8, seen: &mut Vec<u8>) -> Option<Vec<(u8, usize)>> {
    let widget = widgets.iter().find(|w| w.nid == nid)?;
    if widget.kind == OUTPUT {
        return Some(alloc::vec![(nid, 0)]);
    }
    if seen.len() > 6 || seen.contains(&nid) || !matches!(widget.kind, PIN | MIXER | SELECTOR) {
        return None;
    }
    seen.push(nid);
    for (index, &next) in widget.connections.iter().enumerate() {
        if let Some(mut rest) = find_path(widgets, next, seen) {
            rest.insert(0, (nid, index));
            return Some(rest);
        }
    }
    None
}