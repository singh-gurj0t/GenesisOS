//! A host and a simulated controller, run together.
#![allow(dead_code)]

use genesis_bluetooth::Address;
use genesis_bluetooth::bond::Bond;
use genesis_bluetooth::devices::Transport;
use genesis_bluetooth::host::{Host, Output, State, Step};
use genesis_bluetooth::input::Movement;
use genesis_bluetooth::sim::{Device, Packet, Sim};

/// Random numbers, the same each run (xorshift).
pub struct Numbers(pub u64);

impl Numbers {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn fill(&mut self, bytes: &mut [u8]) {
        bytes.iter_mut().for_each(|byte| *byte = self.next() as u8);
    }
}

pub struct World {
    pub host: Host,
    pub sim: Sim,
    pub now: u64,
    pub log: Vec<String>,
    /// The bonds the host gave to be kept.
    pub kept: Vec<Bond>,
    /// Keyboards' reports, and mice's movements.
    pub keys: Vec<(u16, [u8; 8])>,
    pub moves: Vec<Movement>,
    /// What happens to packets on their way to the host.
    pub meddle: Option<Box<dyn FnMut(Packet) -> Vec<Packet>>>,
}

impl World {
    /// A host set up on a simulated controller.
    pub fn new(sim: Sim) -> World {
        let mut world = World::unstarted(sim);
        world.host.start(world.now);
        world.run(200);
        assert_eq!(world.host.state(), &State::Ready);
        world
    }

    pub fn unstarted(sim: Sim) -> World {
        let mut numbers = Numbers(0x2545_F491_4F6C_DD1D);
        World { host: Host::new(Box::new(move |bytes| numbers.fill(bytes))), sim, now: 1000, log: Vec::new(), kept: Vec::new(), keys: Vec::new(), moves: Vec::new(), meddle: None }
    }

    /// Lets `ms` pass, in steps of 5.
    pub fn run(&mut self, ms: u64) {
        let until = self.now + ms;
        while self.now < until {
            self.now += 5;
            self.sim.tick(self.now);
            self.host.tick(self.now);
            self.settle();
        }
    }

    /// Runs until `done` (or `ms` have passed); whether it was.
    pub fn until(&mut self, ms: u64, mut done: impl FnMut(&mut World) -> bool) -> bool {
        let until = self.now + ms;
        while self.now < until {
            if done(self) {
                return true;
            }
            self.run(5);
        }
        done(self)
    }

    /// Passes packets both ways until neither has more to say.
    pub fn settle(&mut self) {
        loop {
            let mut quiet = true;
            while let Some(output) = self.host.output() {
                quiet = false;
                match output {
                    Output::Command(packet) => self.sim.command(&packet),
                    Output::Data(packet) => self.sim.data(&packet),
                    Output::Keep(bond) => self.kept.push(bond),
                    Output::Keys { device, report } => self.keys.push((device, report)),
                    Output::Moved(movement) => self.moves.push(movement),
                    Output::Log(line) => self.log.push(line),
                }
            }
            if let Some(packet) = self.sim.take() {
                quiet = false;
                let packets = match &mut self.meddle {
                    Some(meddle) => meddle(packet),
                    None => vec![packet],
                };
                for packet in packets {
                    match packet {
                        Packet::Event(event) => self.host.event(&event),
                        Packet::Data(data) => self.host.data(&data),
                    }
                }
            }
            if quiet {
                return;
            }
        }
    }

    /// The host kept to the specification's rules.
    pub fn check_rules(&self) {
        assert!(self.sim.violations.is_empty(), "{:#?}", self.sim.violations);
    }
}

/// A world with one device in it, found.
pub fn world_with(device: Device) -> (World, Address, Transport) {
    let (address, transport) = (device.address, device.transport);
    let mut world = World::new(Sim::new(vec![device]));
    world.host.discover();
    world.run(1500);
    (world, address, transport)
}

pub fn step(world: &World) -> Step {
    world.host.pairing().map(|p| p.step.clone()).expect("no pairing")
}

pub fn failure(world: &World) -> String {
    match step(world) {
        Step::Failed(why) => why,
        other => panic!("not failed: {other:?}"),
    }
}

/// Pairs, typing the number or saying yes, whichever is asked.
pub fn pair(world: &mut World, address: Address, transport: Transport) {
    assert!(world.host.pair(address, transport));
    for _ in 0..4 {
        world.until(3000, |w| !matches!(step(w), Step::Connecting | Step::Finishing));
        match step(world) {
            Step::Type { number, .. } => world.sim.press(address, &format!("{number:06}\n")),
            Step::Compare { .. } => {
                world.sim.agree(address, true);
                world.host.confirm(true);
            }
            Step::Unchecked => world.host.confirm(true),
            Step::Done => break,
            other => panic!("{other:?} {:#?} {:#?}", world.log, world.sim.violations),
        }
        world.until(2000, |w| step(w) == Step::Done);
    }
    assert_eq!(step(world), Step::Done, "{:#?}", world.log);
    world.host.stop_pairing();
    // (The device has yet to hear the last of it.)
    world.run(50);
}

pub fn is_connected(world: &World) -> bool {
    world.host.bonds().iter().any(|(_, connected)| *connected)
}

/// What keyboards' reports type, on a US keyboard.
pub fn text(reports: &[(u16, [u8; 8])]) -> String {
    let mut text = String::new();
    let mut last = [0u8; 8];
    for (_, report) in reports {
        for key in report[2..].iter().filter(|&&key| key != 0 && !last[2..].contains(&key)) {
            let shift = report[0] & 0x22 != 0;
            text.push(match key {
                0x04..=0x1D if shift => (b'A' + key - 0x04) as char,
                0x04..=0x1D => (b'a' + key - 0x04) as char,
                0x1E if shift => '!',
                0x1E..=0x26 => (b'1' + key - 0x1E) as char,
                0x27 => '0',
                0x28 => '\n',
                0x2C => ' ',
                0x36 => ',',
                0x37 => '.',
                _ => '?',
            });
        }
        last = *report;
    }
    text
}
