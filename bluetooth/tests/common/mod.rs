//! A host and a simulated controller, run together.
#![allow(dead_code)]

use genesis_bluetooth::bond::Bond;
use genesis_bluetooth::host::{Host, Output, State};
use genesis_bluetooth::sim::{Packet, Sim};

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
        World { host: Host::new(Box::new(move |bytes| numbers.fill(bytes))), sim, now: 1000, log: Vec::new(), kept: Vec::new() }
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
                    Output::Log(line) => self.log.push(line),
                }
            }
            if let Some(packet) = self.sim.take() {
                quiet = false;
                match packet {
                    Packet::Event(event) => self.host.event(&event),
                    Packet::Data(data) => self.host.data(&data),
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
