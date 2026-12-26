//! Setting the controller up and finding devices, against the simulated
//! controller.

mod common;

use common::World;
use genesis_bluetooth::devices::{Kind, Transport};
use genesis_bluetooth::host::State;
use genesis_bluetooth::sim::{Device, Sim};

/// A keyboard and a phone on classic, a mouse on Low Energy.
fn three() -> Vec<Device> {
    vec![Device::classic_keyboard(), Device::mouse(), Device::phone()]
}

#[test]
fn sets_the_controller_up() {
    let world = World::new(Sim::new(three()));
    let local = world.host.local();
    assert!(local.classic && local.low_energy && local.secure_connections);
    assert_eq!(local.address.to_string(), "02:00:5e:00:53:01");
    world.check_rules();
}

#[test]
fn a_dead_controller_is_noticed() {
    let mut sim = Sim::new(three());
    sim.dead = true;
    let mut world = World::unstarted(sim);
    world.host.start(world.now);
    world.run(5000);
    assert!(matches!(world.host.state(), State::Failed(why) if why.contains("0x0c03")), "{:?}", world.host.state());
    // Started again once it's back.
    world.sim.dead = false;
    world.host.start(world.now);
    world.run(200);
    assert_eq!(world.host.state(), &State::Ready);
}

#[test]
fn finds_what_is_around() {
    let mut world = World::new(Sim::new(three()));
    world.host.discover();
    assert!(world.host.discovering());
    world.run(3000);
    // The keyboard and the mouse are there before it's over.
    let around = world.host.around();
    let kinds: Vec<Kind> = around.iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [Kind::Keyboard, Kind::Mouse, Kind::Phone]);
    assert_eq!((around[0].name.as_str(), around[0].signal, around[0].transport), ("Pocket Keyboard", Some(-48), Transport::Classic));
    assert_eq!((around[1].name.as_str(), around[1].signal, around[1].transport, around[1].random), ("Travel Mouse", Some(-55), Transport::LowEnergy, true));
    assert_eq!(around[2].title(), "02:22:33:44:55:04");
    // The phone's name is asked for after the inquiry.
    assert!(world.until(12_000, |w| !w.host.discovering()));
    assert_eq!(world.host.around()[2].name, "Example Phone");
    world.check_rules();
    // No names or addresses in the log.
    assert!(!world.log.is_empty());
    assert!(world.log.iter().all(|line| !line.contains("Pocket") && !line.contains("02:22")), "{:?}", world.log);
}

#[test]
fn a_device_that_does_not_give_its_name() {
    let mut silent = Device::phone();
    silent.name = String::new();
    let mut world = World::new(Sim::new(vec![silent, Device::phone()]));
    world.host.discover();
    assert!(world.until(30_000, |w| !w.host.discovering()));
    world.check_rules();
}

#[test]
fn looking_again_forgets_what_left() {
    let mut world = World::new(Sim::new(three()));
    world.host.discover();
    world.until(30_000, |w| !w.host.discovering());
    world.sim.devices.retain(|d| d.transport == Transport::Classic);
    world.host.discover();
    world.until(30_000, |w| !w.host.discovering());
    let kinds: Vec<Kind> = world.host.around().iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [Kind::Keyboard, Kind::Phone]);
    world.check_rules();
}

#[test]
fn stopping_early() {
    let mut world = World::new(Sim::new(three()));
    world.host.discover();
    world.run(1000);
    world.host.stop_discovering();
    world.run(1000);
    assert!(!world.host.discovering());
    assert!(!world.host.around().is_empty());
    // And again at once, stopped while a name is being asked for (the
    // inquiry's over then, after 10.24 seconds).
    world.host.discover();
    world.run(10_300);
    assert!(world.host.discovering());
    assert_eq!(world.host.around().last().unwrap().name, "");
    world.host.stop_discovering();
    world.run(6000);
    assert_eq!(world.host.around().last().unwrap().name, "");
    world.check_rules();
}

#[test]
fn after_a_pause() {
    let mut world = World::new(Sim::new(three()));
    // Whoever runs the host was held up (saving a file to a slow drive,
    // say) for longer than a controller has to answer, and then it's asked
    // to look: the command's time starts then, not before the pause.
    world.now += 6000;
    world.host.at(world.now);
    world.host.discover();
    world.sim.tick(world.now);
    world.host.tick(world.now);
    world.settle();
    assert_eq!(world.host.state(), &State::Ready);
    assert!(world.until(12_000, |w| !w.host.discovering()));
    assert_eq!(world.host.around().len(), 3);
    world.check_rules();
}
