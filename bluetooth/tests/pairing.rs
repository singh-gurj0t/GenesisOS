//! Pairing, and paired devices coming back, against the simulated
//! controller; and the ways of getting round it.

mod common;

use common::World;
use genesis_bluetooth::Address;
use genesis_bluetooth::devices::{Kind, Transport};
use genesis_bluetooth::host::{Output, Step};
use genesis_bluetooth::sim::{Device, Sim, Trouble};

/// A world with one device in it, found.
fn world_with(device: Device) -> (World, Address, Transport) {
    let (address, transport) = (device.address, device.transport);
    let mut world = World::new(Sim::new(vec![device]));
    world.host.discover();
    world.run(1500);
    (world, address, transport)
}

fn step(world: &World) -> Step {
    world.host.pairing().map(|p| p.step.clone()).expect("no pairing")
}

fn failure(world: &World) -> String {
    match step(world) {
        Step::Failed(why) => why,
        other => panic!("not failed: {other:?}"),
    }
}

/// Pairs, typing the number or saying yes, whichever is asked.
fn pair(world: &mut World, address: Address, transport: Transport) {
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
            other => panic!("{other:?}"),
        }
        world.until(2000, |w| step(w) == Step::Done);
    }
    assert_eq!(step(world), Step::Done);
    world.host.stop_pairing();
}

fn is_connected(world: &World) -> bool {
    world.host.bonds().iter().any(|(_, connected)| *connected)
}

fn strong_keyboard() -> Device {
    Device { strong: true, io: 1, ..Device::classic_keyboard() }
}

#[test]
fn a_classic_keyboard_by_typing_a_number() {
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    assert!(world.host.pair(address, transport));
    assert_eq!(step(&world), Step::Connecting);
    assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
    let Step::Type { number, .. } = step(&world) else { unreachable!() };
    // It says how many digits have been typed.
    let digits = format!("{number:06}");
    world.sim.press(address, &digits[..4]);
    world.run(50);
    assert_eq!(step(&world), Step::Type { number, typed: 4 });
    assert!(world.kept.is_empty() && !is_connected(&world));
    world.sim.press(address, &digits[4..]);
    world.sim.press(address, "\n");
    assert!(world.until(1000, |w| step(w) == Step::Done));
    let bond = &world.kept[0];
    assert_eq!((bond.address, bond.kind, bond.name.as_str()), (address, Kind::Keyboard, "Pocket Keyboard"));
    assert!(bond.authenticated && bond.may_type && !bond.strong);
    assert_eq!(Some(bond.key), world.sim.devices[0].key.map(|(key, _)| key));
    assert!(is_connected(&world));
    assert!(world.log.iter().all(|line| !line.contains(&digits) && !line.contains("Pocket")), "{:?}", world.log);
    world.check_rules();
}

#[test]
fn comparing_numbers() {
    for device in [strong_keyboard(), Device { io: 1, ..Device::private_keyboard() }] {
        let (mut world, address, transport) = world_with(device.clone());
        assert!(world.host.pair(address, transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Compare { .. }) && w.sim.shows(address).is_some()));
        assert_eq!(step(&world), Step::Compare { number: world.sim.shows(address).unwrap() });
        // Neither one's yes is enough.
        world.sim.agree(address, true);
        world.run(500);
        assert!(world.kept.is_empty());
        world.host.confirm(true);
        assert!(world.until(1000, |w| step(w) == Step::Done));
        assert!(world.kept[0].authenticated && world.kept[0].may_type);
        assert_eq!(world.kept[0].strong, transport == Transport::Classic);
        world.check_rules();
        // Either's no is.
        for (ours, theirs) in [(false, true), (true, false)] {
            let (mut world, address, transport) = world_with(device.clone());
            assert!(world.host.pair(address, transport));
            assert!(world.until(3000, |w| matches!(step(w), Step::Compare { .. }) && w.sim.shows(address).is_some()));
            world.sim.agree(address, theirs);
            world.host.confirm(ours);
            world.run(1000);
            assert!(world.host.pairing().is_none_or(|p| matches!(p.step, Step::Failed(_))));
            assert!(world.kept.is_empty() && world.host.connected().is_empty() && !world.sim.connected(address));
        }
    }
}

#[test]
fn a_mouse_without_a_check_may_only_point() {
    let (mut world, address, transport) = world_with(Device::mouse());
    assert!(world.host.pair(address, transport));
    assert!(world.until(3000, |w| step(w) == Step::Done));
    let bond = &world.kept[0];
    assert!(!bond.authenticated && !bond.may_type);
    assert!(is_connected(&world));
    world.check_rules();
}

#[test]
fn a_keyboard_without_a_check_is_the_users_choice() {
    for device in [Device { io: 3, ..Device::classic_keyboard() }, Device { io: 3, ..Device::private_keyboard() }] {
        for yes in [true, false] {
            let (mut world, address, transport) = world_with(device.clone());
            assert!(world.host.pair(address, transport));
            assert!(world.until(3000, |w| step(w) == Step::Unchecked));
            world.run(2000);
            assert!(world.kept.is_empty());
            world.host.confirm(yes);
            world.run(1000);
            if yes {
                assert_eq!(step(&world), Step::Done);
                assert!(!world.kept[0].authenticated && world.kept[0].may_type);
            } else {
                assert!(world.kept.is_empty() && !world.sim.connected(address));
            }
            world.check_rules();
        }
    }
}

#[test]
fn the_wrong_number() {
    for device in [Device::classic_keyboard(), Device::private_keyboard()] {
        let (mut world, address, transport) = world_with(device);
        assert!(world.host.pair(address, transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
        let Step::Type { number, .. } = step(&world) else { unreachable!() };
        world.sim.press(address, &format!("{:06}\n", number ^ 0x40));
        world.run(1000);
        assert!(!failure(&world).is_empty());
        assert!(world.kept.is_empty() && !world.sim.connected(address));
        world.check_rules();
        // The next try can work, with another number.
        world.host.discover();
        world.run(1500);
        pair(&mut world, address, transport);
        world.check_rules();
    }
}

#[test]
fn what_is_turned_down() {
    let le = Device::private_keyboard;
    let classic = Device::classic_keyboard;
    let cases = [
        (classic(), Trouble::OldPairing, "older kind of pairing"),
        (classic(), Trouble::ShortKey(1), "too short"),
        (classic(), Trouble::ShortKey(15), "too short"),
        (strong_keyboard(), Trouble::WeakerEncryption, "weaker"),
        (le(), Trouble::OldPairing, "older kind of pairing"),
        (le(), Trouble::ShortKey(7), "too short"),
        (le(), Trouble::OffCurveKey, "proper"),
        (le(), Trouble::ReflectedKey, "proper"),
        (le(), Trouble::DebugKey, "proper"),
        (Device::mouse(), Trouble::WrongConfirm, "didn't match"),
        (Device::mouse(), Trouble::WrongCheck, "proper"),
    ];
    for (device, trouble, why) in cases {
        let (mut world, address, transport) = world_with(Device { trouble, ..device });
        assert!(world.host.pair(address, transport));
        // Everything it's asked, its user does.
        world.until(5000, |w| {
            match step(w) {
                Step::Type { number, .. } => w.sim.press(address, &format!("{number:06}\n")),
                Step::Compare { .. } => {
                    w.sim.agree(address, true);
                    w.host.confirm(true);
                }
                _ => {}
            }
            step(w).over()
        });
        assert!(failure(&world).contains(why), "{trouble:?}: {:?}", step(&world));
        world.run(500);
        assert!(world.kept.is_empty(), "{trouble:?}");
        assert!(world.host.bonds().is_empty() && !world.sim.connected(address), "{trouble:?}");
        if trouble != Trouble::WeakerEncryption {
            world.check_rules();
        }
    }
}

#[test]
fn one_that_stops_answering() {
    let (mut world, address, transport) = world_with(Device { trouble: Trouble::Silent, ..Device::mouse() });
    assert!(world.host.pair(address, transport));
    assert!(!world.until(29_000, |w| step(w).over()));
    assert!(world.until(3000, |w| step(w).over()));
    assert!(failure(&world).contains("too long"));
    world.run(500);
    assert!(!world.sim.connected(address));
    // Cancelled halfway: nothing's left of it.
    for ms in [50, 200, 450, 600] {
        for device in [Device::classic_keyboard(), Device::private_keyboard()] {
            let (mut world, address, transport) = world_with(device);
            assert!(world.host.pair(address, transport));
            world.run(ms);
            world.host.stop_pairing();
            assert!(world.host.pairing().is_none());
            world.run(1500);
            assert!(world.host.connected().is_empty() && !world.sim.connected(address), "{ms} {transport:?}");
            world.check_rules();
            // And it can be started again.
            pair(&mut world, address, transport);
        }
    }
}

#[test]
fn paired_devices_come_back() {
    for device in [strong_keyboard(), Device::classic_keyboard()] {
        let (mut world, address, transport) = world_with(device);
        // Unknown yet, it can't call.
        assert!(!world.sim.knock(address));
        pair(&mut world, address, transport);
        world.sim.leave(address);
        world.run(1000);
        assert!(!is_connected(&world));
        world.sim.devices[0].answers = true;
        assert!(world.sim.knock(address));
        assert!(world.until(2000, |w| is_connected(w)));
        // After a restart, it's called once, from what was kept.
        let mut again = World::new(Sim::new(world.sim.devices.clone()));
        let kept = world.kept.iter().map(|b| genesis_bluetooth::bond::Bond::load(&b.save()).unwrap()).collect();
        again.host.set_bonds(kept);
        assert!(again.until(3000, |w| is_connected(w)));
        world.check_rules();
        again.check_rules();
    }
    // Low Energy ones are heard; this one at another address each time.
    let (mut world, address, transport) = world_with(Device::private_keyboard());
    pair(&mut world, address, transport);
    assert_eq!(world.kept[0].address.to_string(), "c2:22:33:44:55:03");
    assert!(world.kept[0].identity.is_some());
    for _ in 0..3 {
        let was = world.sim.devices[0].address;
        world.sim.leave(was);
        world.run(1000);
        assert!(!is_connected(&world));
        let now = world.sim.change_address(was);
        assert_ne!(now, was);
        world.sim.devices[0].answers = true;
        world.sim.devices[0].visible = true;
        assert!(world.until(3000, |w| is_connected(w)));
        assert!(world.sim.connected(now));
    }
    world.check_rules();
}

#[test]
fn someone_else_at_a_paired_devices_address() {
    for device in [strong_keyboard(), Device::classic_keyboard(), Device::mouse(), Device::private_keyboard()] {
        for key in [None, Some(([0x42; 16], 8))] {
            let (mut world, address, transport) = world_with(device.clone());
            pair(&mut world, address, transport);
            let real = world.sim.devices[0].key;
            world.sim.leave(address);
            world.run(1000);
            // The same address (and here even the same name), without the
            // key, or with another.
            world.sim.devices[0].key = key;
            world.sim.devices[0].answers = true;
            world.sim.devices[0].visible = true;
            world.sim.knock(address);
            for _ in 0..200 {
                world.run(100);
                assert!(!is_connected(&world));
            }
            // It's never paired with anew by itself; the real one can come
            // back, if a little later.
            assert_eq!((world.kept.len(), world.host.bonds().len()), (1, 1));
            world.sim.devices[0].key = real;
            world.sim.knock(address);
            assert!(world.until(70_000, |w| is_connected(w) || (transport == Transport::Classic && w.sim.knock(address) && false)));
            world.check_rules();
        }
    }
}

#[test]
fn a_paired_device_whose_encryption_gets_worse() {
    let cases = [(strong_keyboard(), Trouble::WeakerEncryption), (strong_keyboard(), Trouble::ShortKey(1)), (Device::classic_keyboard(), Trouble::ShortKey(7))];
    for (device, trouble) in cases {
        let (mut world, address, transport) = world_with(device);
        pair(&mut world, address, transport);
        world.sim.leave(address);
        world.run(500);
        world.sim.devices[0].answers = true;
        world.sim.devices[0].trouble = trouble;
        assert!(world.sim.knock(address));
        assert!(!world.until(5000, |w| is_connected(w)));
        assert!(!world.sim.connected(address));
    }
}

/// What the host sends in answer to an event: opcodes and parameters.
fn answers(world: &mut World, event: &[u8]) -> Vec<(u16, Vec<u8>)> {
    world.host.event(event);
    let mut sent = Vec::new();
    while let Some(output) = world.host.output() {
        if let Output::Command(packet) = output {
            let opcode = u16::from_le_bytes([packet[0], packet[1]]);
            sent.push((opcode, packet[3..].to_vec()));
            world.host.event(&[0x0E, 4, 1, packet[0], packet[1], 0]);
        }
    }
    sent
}

#[test]
fn nothing_pairs_by_itself() {
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    world.host.connect(address, transport);
    assert!(world.until(2000, |w| w.host.connected().len() == 1));
    let bytes = address.0.to_vec();
    let event = |code: u8, rest: &[u8]| [&[code, 6 + rest.len() as u8][..], &address.0, rest].concat();
    // Asked for a key: none; to pair: not allowed (0x18); the rest: no.
    assert_eq!(answers(&mut world, &event(0x17, &[])), [(0x040C, bytes.clone())]);
    assert_eq!(answers(&mut world, &event(0x31, &[])), [(0x0434, [&bytes[..], &[0x18]].concat())]);
    assert_eq!(answers(&mut world, &event(0x33, &[1, 0, 0, 0])), [(0x042D, bytes.clone())]);
    assert_eq!(answers(&mut world, &event(0x34, &[])), [(0x042F, bytes.clone())]);
    assert_eq!(answers(&mut world, &event(0x35, &[])), [(0x0433, bytes.clone())]);
    // A key it's given anyway isn't kept.
    assert_eq!(answers(&mut world, &event(0x18, &[[7; 16].as_slice(), &[8]].concat())), []);
    assert!(world.kept.is_empty() && world.host.bonds().is_empty() && world.host.pairing().is_none());
    // And an old PIN pairing ends the connection.
    let sent = answers(&mut world, &event(0x16, &[]));
    assert_eq!(sent.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>(), [0x040E, 0x0406]);
}

#[test]
fn encryption_without_the_check_of_the_key() {
    // A paired device calls, and says it's encrypted (the controller
    // passes that on) without having been asked to show its key: the host
    // asks, and until it's shown nothing counts (BIAS).
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    pair(&mut world, address, transport);
    world.sim.leave(address);
    world.run(500);
    world.sim.dead = true;
    let connected = [&[0x03, 11, 0, 0x05, 0x01][..], &address.0, &[1, 0]].concat();
    let sent = answers(&mut world, &[&[0x04, 10][..], &address.0, &[0x40, 0x25, 0, 1]].concat());
    assert_eq!(sent, [(0x0409, [&address.0[..], &[0]].concat())]);
    let sent = answers(&mut world, &connected);
    assert!(sent.contains(&(0x0411, vec![0x05, 0x01])), "{sent:x?}");
    let sent = answers(&mut world, &[0x08, 4, 0, 0x05, 0x01, 1]);
    assert!(sent.is_empty() && !is_connected(&world), "{sent:x?}");
    // The key size alone doesn't count either.
    world.host.event(&[0x0E, 7, 1, 0x08, 0x14, 0, 0x05, 0x01, 16]);
    assert!(!is_connected(&world));
    // It fails the check: ended.
    let sent = answers(&mut world, &[0x06, 3, 0x05, 0x05, 0x01]);
    assert_eq!(sent, [(0x0406, vec![0x05, 0x01, 0x13])]);
}

#[test]
fn forgetting() {
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    pair(&mut world, address, transport);
    assert!(world.host.is_paired(address, false, transport));
    world.host.forget(address, transport);
    world.run(1000);
    assert!(world.host.bonds().is_empty() && !world.sim.connected(address));
    // Nothing listens for it any more.
    assert!(!world.sim.knock(address));
    world.check_rules();
}
