//! Keyboards that type and mice that move, against the simulated ones; and
//! what's typed that mustn't count.

mod common;

use common::{World, failure, is_connected, pair, step, text, world_with};
use genesis_bluetooth::bond::Bond;
use genesis_bluetooth::devices::Transport;
use genesis_bluetooth::host::{Output, Step};
use genesis_bluetooth::input::Movement;
use genesis_bluetooth::sim::{Device, Packet, Sim, Trouble};

const TEXT: &str = "Hello, Genesis. 1290!\n";

/// A keyboard's reports on classic, for a test's own.
fn data(handle: u16, cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut packet = (handle | 2 << 12).to_le_bytes().to_vec();
    for word in [payload.len() as u16 + 4, payload.len() as u16, cid] {
        packet.extend_from_slice(&word.to_le_bytes());
    }
    [&packet[..], payload].concat()
}

#[test]
fn keyboards_type() {
    let low_energy = Device { transport: Transport::LowEnergy, random: true, class: 0x03C1, mtu: 23, ..Device::classic_keyboard() };
    // (Slots or a bit for each key; packets of 23, 185 and 517 bytes.)
    for device in [Device::classic_keyboard(), Device::private_keyboard(), Device { mtu: 517, ..Device::private_keyboard() }, low_energy] {
        let (mut world, address, transport) = world_with(device.clone());
        pair(&mut world, address, transport);
        assert!(world.keys.is_empty());
        world.sim.press(address, TEXT);
        world.run(2000);
        assert_eq!(text(&world.keys), TEXT, "{transport:?} {}", device.mtu);
        assert_eq!(world.keys.last().unwrap().1, [0; 8]);
        assert!(world.moves.is_empty());
        assert_eq!(world.kept.len(), 1);
        assert_eq!(world.kept[0].services[0].descriptor, device.descriptor);
        world.check_rules();
    }
}

#[test]
fn mice_move() {
    let classic = Device { transport: Transport::Classic, random: false, class: 0x002580, address: Device::classic_keyboard().address, ..Device::mouse() };
    for device in [Device::mouse(), classic] {
        let (mut world, address, transport) = world_with(device);
        pair(&mut world, address, transport);
        for (dx, dy, wheel, buttons) in [(5, -7, 0, 0), (-2000, 2000, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1), (3, 0, 0, 1), (0, 0, 0, 0), (0, 0, 0, 0b11111)] {
            world.sim.move_mouse(address, dx, dy, wheel, buttons);
        }
        world.run(500);
        let moved = |dx, dy, wheel, buttons| Movement { dx, dy, wheel, buttons };
        let all = [moved(5, -7, 0, 0), moved(-2000, 2000, 0, 0), moved(0, 0, 1, 0), moved(0, 0, 0, 1), moved(3, 0, 0, 1), moved(0, 0, 0, 0), moved(0, 0, 0, 0b111)];
        assert_eq!(world.moves, all, "{transport:?}");
        // Gone with its buttons down: they're let go.
        world.sim.leave(address);
        world.run(100);
        assert_eq!(world.moves[all.len()..], [moved(0, 0, 0, 0)]);
        assert!(world.keys.is_empty());
        world.check_rules();
    }
}

#[test]
fn typing_after_coming_back() {
    for device in [Device::classic_keyboard(), Device::private_keyboard()] {
        let (mut world, address, transport) = world_with(device);
        pair(&mut world, address, transport);
        // It goes with a key down: that's let go, once.
        let down = if transport == Transport::Classic { vec![2, 0, 4, 0, 0, 0, 0, 0] } else { [&[2, 1][..], &[0; 13]].concat() };
        world.sim.peer(address).unwrap().send_report(&down);
        world.run(50);
        assert_eq!(world.keys.last().unwrap().1, [2, 0, 4, 0, 0, 0, 0, 0]);
        world.sim.leave(address);
        world.run(1000);
        assert_eq!(world.keys.len(), 2);
        assert_eq!(world.keys[1].1, [0; 8]);
        // Typed on while it's away: that brings it back, on the PC as it was
        // and on one started anew.
        world.sim.devices[0].answers = true;
        world.sim.devices[0].visible = true;
        let mut again = World::new(Sim::new(world.sim.devices.clone()));
        again.host.set_bonds(world.kept.iter().map(|b| Bond::load(&b.save()).unwrap()).collect());
        for world in [&mut world, &mut again] {
            world.keys.clear();
            world.sim.press(address, TEXT);
            world.run(6000);
            assert_eq!(text(&world.keys), TEXT, "{transport:?}");
            world.check_rules();
        }
        // What it sends was asked once, when it was paired.
        assert_eq!((world.kept.len(), again.kept.len()), (1, 0));
    }
}

#[test]
fn a_device_that_changed() {
    // Its reports are somewhere else since its own software was updated:
    // it's asked again, and that's kept.
    let (mut world, address, transport) = world_with(Device::private_keyboard());
    pair(&mut world, address, transport);
    world.sim.leave(address);
    let mut bond = world.kept[0].clone();
    for report in &mut bond.services[0].reports {
        (report.attribute, report.settings) = (90, 91);
    }
    world.sim.devices[0].answers = true;
    world.sim.devices[0].visible = true;
    let mut again = World::new(Sim::new(world.sim.devices.clone()));
    again.host.set_bonds(vec![bond]);
    assert!(again.until(5000, |w| !w.kept.is_empty()));
    assert_eq!(again.kept[0].services, world.kept[0].services);
    again.sim.press(address, "ok");
    again.run(500);
    assert_eq!(text(&again.keys), "ok");
    again.check_rules();
}

#[test]
fn typing_before_it_is_secure() {
    // Its key presses come as soon as it's connected, on channels that
    // aren't there and on those that are: none count, not when it's paired
    // for the first time, nor when it comes back.
    for device in [Device::classic_keyboard(), Device::private_keyboard()] {
        let (mut world, address, transport) = world_with(Device { trouble: Trouble::TypesEarly, ..device });
        world.host.connect(address, transport);
        world.run(1000);
        assert!(world.sim.connected(address) && world.keys.is_empty());
        world.host.disconnect(address, transport);
        world.run(500);
        assert!(world.host.pair(address, transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
        world.run(1000);
        assert!(world.keys.is_empty(), "{transport:?}");
        world.host.stop_pairing();
        world.run(500);
        pair(&mut world, address, transport);
        world.run(1000);
        world.sim.leave(address);
        world.run(500);
        world.keys.clear();
        // Someone at its address, without the key.
        world.sim.devices[0].key = None;
        world.sim.devices[0].answers = true;
        world.sim.devices[0].visible = true;
        world.sim.knock(address);
        world.run(8000);
        assert!(world.keys.is_empty() && !is_connected(&world), "{transport:?}");
    }
}

#[test]
fn a_mouse_that_types() {
    // Paired without a check, as mice are: it may point, but the keys it
    // turns out to have don't count.
    let device = Device { descriptor: Device::classic_keyboard().descriptor, report_id: 1, ..Device::mouse() };
    let (mut world, address, transport) = world_with(device);
    pair(&mut world, address, transport);
    assert!(!world.kept[0].may_type);
    world.sim.press(address, TEXT);
    world.run(2000);
    assert!(world.keys.is_empty());
    world.check_rules();
}

#[test]
fn a_keyboard_the_user_trusts_anyway() {
    let (mut world, address, transport) = world_with(Device { io: 3, ..Device::classic_keyboard() });
    pair(&mut world, address, transport);
    world.sim.press(address, "yes");
    world.run(500);
    assert_eq!(text(&world.keys), "yes");
}

#[test]
fn a_device_that_does_not_say_what_it_sends() {
    let devices = [
        Device { trouble: Trouble::NoDescriptor, ..Device::classic_keyboard() },
        // No service discovery; no HID channels.
        Device { services: vec![0x11, 0x13], ..Device::classic_keyboard() },
        Device { services: vec![0x01], ..Device::classic_keyboard() },
        // More than the 2 KB that's taken.
        Device { descriptor: vec![0x05; 3000], ..Device::private_keyboard() },
    ];
    for device in devices {
        let (mut world, address, transport) = world_with(device);
        assert!(world.host.pair(address, transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
        let Step::Type { number, .. } = step(&world) else { unreachable!() };
        world.sim.press(address, &format!("{number:06}\n"));
        assert!(world.until(25_000, |w| step(w).over()));
        assert!(!failure(&world).is_empty());
        world.run(1000);
        // Nothing's kept of it.
        assert!(world.kept.is_empty() && world.host.bonds().is_empty() && !world.sim.connected(address));
        assert!(world.keys.is_empty());
        world.check_rules();
    }
}

#[test]
fn a_stranger_asks_for_channels() {
    // Connected, but never paired: no channel, and what's sent as if there
    // were one counts for nothing.
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    world.host.connect(address, transport);
    assert!(world.until(2000, |w| w.sim.connected(address)));
    for psm in [0x11, 0x13] {
        world.sim.peer(address).unwrap().open(psm);
    }
    world.run(100);
    assert!(!world.sim.peer(address).unwrap().ready());
    for cid in 0x40..0x50 {
        world.host.data(&data(0x0101, cid, &[0xA1, 1, 0, 0, 4, 0, 0, 0, 0, 0]));
        while let Some(output) = world.host.output() {
            assert!(!matches!(output, Output::Keys { .. } | Output::Moved(_)));
        }
    }
}

#[test]
fn forgotten_with_a_key_down() {
    let (mut world, address, transport) = world_with(Device::classic_keyboard());
    pair(&mut world, address, transport);
    world.sim.peer(address).unwrap().send_report(&[0, 0, 4, 0, 0, 0, 0, 0]);
    world.run(50);
    world.host.forget(address, transport);
    world.sim.peer(address).unwrap().send_report(&[0, 0, 5, 0, 0, 0, 0, 0]);
    world.run(1000);
    let reports: Vec<_> = world.keys.iter().map(|(_, report)| *report).collect();
    assert_eq!(reports, [[0, 0, 4, 0, 0, 0, 0, 0], [0; 8]]);
}

#[test]
fn a_keyboard_and_a_mouse_at_once() {
    let mut world = World::new(Sim::new(vec![Device::classic_keyboard(), Device::mouse(), Device::private_keyboard()]));
    world.host.discover();
    world.run(1500);
    for device in [Device::classic_keyboard(), Device::mouse(), Device::private_keyboard()] {
        pair(&mut world, device.address, device.transport);
        world.host.discover();
        world.run(1500);
    }
    assert_eq!(world.host.bonds().iter().filter(|(_, connected)| *connected).count(), 3);
    world.sim.press(Device::classic_keyboard().address, "classic");
    world.sim.press(Device::private_keyboard().address, "energy");
    for _ in 0..50 {
        world.sim.move_mouse(Device::mouse().address, 1, 2, 0, 0);
        world.run(10);
    }
    let from = |device: u16| text(&world.keys.iter().filter(|(d, _)| *d == device).copied().collect::<Vec<_>>());
    let mut devices: Vec<u16> = world.keys.iter().map(|(device, _)| *device).collect();
    devices.sort();
    devices.dedup();
    assert_eq!(devices.iter().map(|&d| from(d)).collect::<Vec<_>>(), ["classic", "energy"]);
    assert_eq!(world.moves.iter().map(|m| (m.dx, m.dy)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)), (50, 100));
    world.check_rules();
}

#[test]
fn pairing_another_leaves_the_first_alone() {
    let first = Device::classic_keyboard();
    let second = Device { address: Device::phone().address, ..Device::classic_keyboard() };
    for cancel in [true, false] {
        let mut world = World::new(Sim::new(vec![first.clone(), second.clone()]));
        world.host.discover();
        world.run(1500);
        pair(&mut world, first.address, first.transport);
        world.host.discover();
        world.run(1500);
        assert!(world.host.pair(second.address, second.transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
        if cancel {
            world.host.stop_pairing();
        } else {
            // The wrong number.
            world.sim.press(second.address, "000001\n");
        }
        world.run(1000);
        assert!(world.sim.connected(first.address) && !world.sim.connected(second.address));
        assert_eq!(world.kept.len(), 1);
        world.sim.press(first.address, "still here");
        world.run(1000);
        assert_eq!(text(&world.keys), "still here");
        world.check_rules();
    }
}

#[test]
fn while_its_encryption_changes() {
    // Until the new key's size is known, nothing it sends counts (not even
    // a mouse's movements), and a channel it asks for waits.
    let device = Device { transport: Transport::Classic, random: false, class: 0x002580, address: Device::classic_keyboard().address, ..Device::mouse() };
    let (mut world, address, transport) = world_with(device);
    pair(&mut world, address, transport);
    let handle = 0x0101u16;
    let changed = [0x08, 4, 0, handle as u8, (handle >> 8) as u8, 1];
    // (Its interrupt channel, by this side's number for it.)
    let moved = |world: &mut World| {
        world.sim.move_mouse(address, 1, 1, 0, 0);
        world.sim.tick(world.now);
        while let Some(Packet::Data(data)) = world.sim.take() {
            world.host.data(&data);
        }
    };
    moved(&mut world);
    world.settle();
    assert_eq!(world.moves.len(), 1);
    world.host.event(&changed);
    assert!(!is_connected(&world));
    moved(&mut world);
    world.sim.peer(address).unwrap().open(0x13);
    moved(&mut world);
    let mut asks_size = false;
    while let Some(output) = world.host.output() {
        assert!(!matches!(output, Output::Moved(_)));
        asks_size |= matches!(&output, Output::Command(packet) if packet[..2] == [0x08, 0x14]);
    }
    assert!(asks_size);
    world.host.event(&[0x0E, 7, 1, 0x08, 0x14, 0, handle as u8, (handle >> 8) as u8, 16]);
    assert!(is_connected(&world));
    world.settle();
    moved(&mut world);
    world.settle();
    assert_eq!(world.moves.len(), 2);
    // Turned off altogether, the connection ends.
    world.host.event(&[0x08, 4, 0, handle as u8, (handle >> 8) as u8, 0]);
    world.run(500);
    assert!(!world.sim.connected(address));
    // Back, it asks for its channels just as the key changes: they wait for
    // the key's size too.
    world.sim.devices[0].trouble = Trouble::Idle;
    world.sim.knock(address);
    assert!(world.until(5000, |w| is_connected(w)));
    world.run(100);
    let handle = handle + 1;
    world.host.event(&[0x08, 4, 0, handle as u8, (handle >> 8) as u8, 1]);
    world.sim.peer(address).unwrap().open(0x11);
    world.sim.tick(world.now);
    while let Some(Packet::Data(data)) = world.sim.take() {
        world.host.data(&data);
    }
    // (Answers to its asking, on the signalling channel: first "pending".)
    let answer = |world: &mut World| {
        let mut results = Vec::new();
        while let Some(output) = world.host.output() {
            if let Output::Data(packet) = output
                && packet[6..9] == [1, 0, 3]
            {
                results.push(u16::from_le_bytes([packet[16], packet[17]]));
            }
        }
        results
    };
    assert_eq!(answer(&mut world), [1]);
    world.host.event(&[0x0E, 7, 1, 0x08, 0x14, 0, handle as u8, (handle >> 8) as u8, 16]);
    world.host.tick(world.now);
    assert_eq!(answer(&mut world), [0]);
}

#[test]
fn a_device_that_does_nothing_more() {
    for device in [Device::classic_keyboard(), Device::private_keyboard()] {
        // Paired, it never says what it sends.
        let (mut world, address, transport) = world_with(Device { trouble: Trouble::Idle, ..device.clone() });
        assert!(world.host.pair(address, transport));
        assert!(world.until(3000, |w| matches!(step(w), Step::Type { .. })));
        let Step::Type { number, .. } = step(&world) else { unreachable!() };
        world.sim.press(address, &format!("{number:06}\n"));
        assert!(!world.until(15_000, |w| step(w).over()));
        assert!(world.until(8000, |w| step(w).over()));
        assert!(failure(&world).contains("too long"));
        assert!(world.kept.is_empty());
        // Or it did, then came back and stays silent: it's let go in the
        // end, and is still a paired device.
        let (mut world, address, transport) = world_with(device);
        pair(&mut world, address, transport);
        world.sim.leave(address);
        world.run(500);
        world.sim.devices[0].trouble = Trouble::Idle;
        (world.sim.devices[0].answers, world.sim.devices[0].visible) = (true, true);
        world.sim.knock(address);
        assert!(world.until(5000, |w| w.sim.connected(address)));
        (world.sim.devices[0].answers, world.sim.devices[0].visible) = (false, false);
        assert!(world.until(70_000, |w| !w.sim.connected(address)), "{transport:?}");
        assert_eq!(world.host.bonds().len(), 1);
    }
}
