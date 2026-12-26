//! Connections, against the simulated controller: made, ended, and the
//! data on them.

mod common;

use common::World;
use genesis_bluetooth::Address;
use genesis_bluetooth::devices::Transport;
use genesis_bluetooth::host::State;
use genesis_bluetooth::sim::Sim;

fn keyboard() -> Address {
    Address::parse("02:22:33:44:55:01").unwrap()
}

fn mouse() -> Address {
    Address::parse("c2:22:33:44:55:02").unwrap()
}

/// A host connected to the keyboard and the mouse.
fn connected() -> World {
    let mut world = World::new(Sim::demo());
    world.host.discover();
    world.run(2000);
    assert!(world.host.connect(keyboard(), Transport::Classic));
    // (One at a time, and not while looking for others.)
    assert!(!world.host.discovering());
    assert!(!world.host.connect(mouse(), Transport::LowEnergy));
    assert!(world.until(2000, |w| w.host.connected().len() == 1));
    assert!(world.host.connect(mouse(), Transport::LowEnergy));
    assert!(world.until(2000, |w| w.host.connected().len() == 2));
    world
}

fn words(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

#[test]
fn connects_and_answers() {
    let mut world = connected();
    let peer = world.sim.peer(keyboard()).unwrap();
    // Which features (2), which fixed channels (3), something unknown (9).
    for kind in [2u16, 3, 9] {
        peer.signal(0x0A, &kind.to_le_bytes());
    }
    // Channels: HID's, but nothing's been agreed about keys; and a service
    // there isn't.
    peer.open(0x0011);
    peer.open(0x0019);
    world.run(300);
    let answers = world.sim.peer(keyboard()).unwrap().answers.clone();
    assert_eq!(answers[0], (0x0B, vec![2, 0, 0, 0, 0x80, 0, 0, 0]));
    assert_eq!(answers[1], (0x0B, vec![3, 0, 0, 0, 0x02, 0, 0, 0, 0, 0, 0, 0]));
    assert_eq!(answers[2], (0x0B, vec![9, 0, 1, 0]));
    // Security block (3), no such service (2).
    assert_eq!(answers[3], (0x03, words(&[0, 0x71, 3, 0])));
    assert_eq!(answers[4], (0x03, words(&[0, 0x72, 2, 0])));
    // The mouse got the timing it asked for.
    world.run(500);
    let mouse = world.sim.peer(mouse()).unwrap();
    assert_eq!(mouse.answers, [(0x13, vec![0, 0])]);
    assert_eq!(mouse.timing, Some((9, 12, 20, 300)));
    world.check_rules();
}

#[test]
fn never_sends_more_than_there_is_room_for() {
    let mut world = connected();
    // Twenty echoes asked for at once: the controller has room for four
    // packets, and would note a fifth.
    let peer = world.sim.peer(keyboard()).unwrap();
    for i in 0..20u8 {
        peer.signal(0x08, &[i; 40]);
    }
    world.run(400);
    let answers = world.sim.peer(keyboard()).unwrap().answers.clone();
    assert_eq!(answers, (0..20u8).map(|i| (0x09, vec![i; 40])).collect::<Vec<_>>());
    world.check_rules();
}

#[test]
fn devices_that_are_not_there() {
    let mut sim = Sim::demo();
    sim.devices.iter_mut().for_each(|d| d.answers = false);
    let mut world = World::new(sim);
    assert!(world.host.connect(keyboard(), Transport::Classic));
    // The controller gives up on a classic one by itself; Low Energy's is
    // cancelled.
    assert!(!world.until(4000, |w| w.host.connect(mouse(), Transport::LowEnergy)));
    assert!(world.until(2000, |w| w.host.connect(mouse(), Transport::LowEnergy)));
    assert!(!world.until(9000, |w| w.host.connect(keyboard(), Transport::Classic)));
    world.sim.devices.iter_mut().for_each(|d| d.answers = true);
    world.sim.devices[1].answers = false;
    assert!(world.until(2000, |w| w.host.connect(keyboard(), Transport::Classic)));
    assert!(world.until(1000, |w| w.host.connected() == [(keyboard(), Transport::Classic)]));
    assert_eq!(world.host.state(), &State::Ready);
    world.check_rules();
}

#[test]
fn links_end() {
    let mut world = connected();
    // It goes out of reach with answers waiting: the room they had in the
    // controller is there again for the next connection.
    let peer = world.sim.peer(keyboard()).unwrap();
    for i in 0..20u8 {
        peer.signal(0x08, &[i; 40]);
    }
    world.run(20);
    world.sim.leave(keyboard());
    assert!(world.until(500, |w| w.host.connected() == [(mouse(), Transport::LowEnergy)]));
    world.sim.devices[0].answers = true;
    assert!(world.host.connect(keyboard(), Transport::Classic));
    assert!(world.until(1000, |w| w.host.connected().len() == 2));
    let peer = world.sim.peer(keyboard()).unwrap();
    for i in 0..20u8 {
        peer.signal(0x08, &[i; 40]);
    }
    world.run(400);
    assert_eq!(world.sim.peer(keyboard()).unwrap().answers.len(), 20);
    // Ended from here.
    world.host.disconnect(mouse(), Transport::LowEnergy);
    assert!(world.until(500, |w| !w.sim.connected(mouse())));
    assert_eq!(world.host.connected(), [(keyboard(), Transport::Classic)]);
    world.check_rules();
}

#[test]
fn data_before_its_connection() {
    let mut world = World::new(Sim::demo());
    assert!(world.host.connect(keyboard(), Transport::Classic));
    while let Some(output) = world.host.output() {
        assert!(!matches!(output, genesis_bluetooth::host::Output::Data(_)));
    }
    // The command's taken; then an echo request comes, and only then the
    // news that the connection's made.
    world.host.event(&[0x0F, 4, 0, 1, 0x05, 0x04]);
    world.host.data(&[0x01, 0x21, 10, 0, 6, 0, 1, 0, 0x08, 5, 2, 0, 7, 7]);
    assert!(world.host.output().is_none());
    world.host.event(&[0x03, 11, 0, 0x01, 0x01, 0x01, 0x55, 0x44, 0x33, 0x22, 0x02, 1, 0]);
    let answer = [0x01, 0x21, 10, 0, 6, 0, 1, 0, 0x09, 5, 2, 0, 7, 7];
    assert_eq!(world.host.output(), Some(genesis_bluetooth::host::Output::Data(answer.to_vec())));
}

#[test]
fn nothing_connects_by_itself() {
    let mut world = World::new(Sim::demo());
    // Nothing's listening for devices, so none can ask.
    assert!(!world.sim.knock(keyboard()));
    // Were one to anyway, it's rejected.
    world.host.event(&[0x04, 10, 0x01, 0x55, 0x44, 0x33, 0x22, 0x02, 0x40, 0x25, 0, 1]);
    let sent = world.host.output();
    assert!(matches!(&sent, Some(genesis_bluetooth::host::Output::Command(c)) if c[..2] == [0x0A, 0x04]), "{sent:?}");
    assert!(world.host.connected().is_empty());
}
