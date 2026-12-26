//! Broken packets, at random: nothing a controller or a device sends may
//! make the host panic, fill the memory, or take a key press it shouldn't.
//!
//! The numbers are the same each run; `BLUETOOTH_ROUNDS=20` does twenty
//! times as many, and `BLUETOOTH_SEED` starts somewhere else. A failure
//! says which seed it was.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::{Numbers, World};
use genesis_bluetooth::bond::Bond;
use genesis_bluetooth::devices::{Transport, records};
use genesis_bluetooth::gatt::{self, Gatt};
use genesis_bluetooth::hci::{self, Assembler};
use genesis_bluetooth::host::Step;
use genesis_bluetooth::input::Decoder;
use genesis_bluetooth::l2cap::Mux;
use genesis_bluetooth::sdp::{self, Query};
use genesis_bluetooth::sim::{Device, Packet, Sim, Trouble};
use genesis_bluetooth::smp::Smp;
use genesis_bluetooth::{Address, intel};

/// Counts the memory a test's thread has, and the most it had.
struct Counting;

thread_local! {
    static NOW: Cell<isize> = const { Cell::new(0) };
    static MOST: Cell<isize> = const { Cell::new(0) };
}

fn count(change: isize) {
    let _ = NOW.try_with(|now| {
        now.set(now.get() + change);
        let _ = MOST.try_with(|most| most.set(most.get().max(now.get())));
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The most memory `f` had at once, beyond what there was before.
fn memory(f: impl FnOnce()) -> isize {
    let before = NOW.with(Cell::get);
    MOST.with(|most| most.set(before));
    f();
    MOST.with(Cell::get) - before
}

/// One seed after the other.
fn seeds(rounds: u64) -> impl Iterator<Item = u64> {
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let first = number("BLUETOOTH_SEED").unwrap_or(1);
    (0..rounds * number("BLUETOOTH_ROUNDS").unwrap_or(1)).map(move |i| {
        eprintln!("seed {}", first + i);
        first + i
    })
}

fn numbers(seed: u64) -> Numbers {
    let mut numbers = Numbers(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    numbers.next();
    numbers
}

fn below(numbers: &mut Numbers, most: usize) -> usize {
    (numbers.next() >> 8) as usize % most.max(1)
}

fn random(numbers: &mut Numbers, most: usize) -> Vec<u8> {
    let mut bytes = vec![0; below(numbers, most + 1)];
    numbers.fill(&mut bytes);
    bytes
}

/// Breaks a packet: a bit, a byte (often to an extreme), cut short, longer,
/// a piece twice, or something else altogether.
fn damage(numbers: &mut Numbers, packet: &mut Vec<u8>) {
    for _ in 0..1 + below(numbers, 3) {
        let at = below(numbers, packet.len());
        match below(numbers, 8) {
            0 | 1 if !packet.is_empty() => packet[at] ^= 1 << below(numbers, 8),
            2 | 3 if !packet.is_empty() => packet[at] = [0, 1, 0x7F, 0x80, 0xFF, numbers.next() as u8][below(numbers, 6)],
            4 => packet.truncate(at),
            5 => packet.extend(random(numbers, 40)),
            6 => {
                let piece = packet[at..].to_vec();
                packet.extend(piece);
            }
            _ if below(numbers, 8) == 0 => *packet = random(numbers, 80),
            _ => {}
        }
    }
}

/// Makes a data packet's lengths right again, so that what's broken in it
/// gets further.
fn lengths(packet: &mut [u8]) {
    let whole = packet.len();
    if whole >= 8 {
        packet[2..4].copy_from_slice(&(whole as u16 - 4).to_le_bytes());
        packet[4..6].copy_from_slice(&(whole as u16 - 8).to_le_bytes());
    }
}

/// Breaks one packet in `every`: data, and events if told to; now and then
/// one's lost, or comes twice.
fn meddler(seed: u64, every: usize, events: bool) -> Box<dyn FnMut(Packet) -> Vec<Packet>> {
    let mut numbers = numbers(seed ^ 0x5555);
    Box::new(move |packet| {
        if below(&mut numbers, every) != 0 {
            return vec![packet];
        }
        match packet {
            Packet::Event(mut event) if events => {
                damage(&mut numbers, &mut event);
                // Its own length is mostly right.
                if event.len() >= 2 && below(&mut numbers, 4) != 0 {
                    event[1] = (event.len() - 2) as u8;
                }
                vec![Packet::Event(event)]
            }
            Packet::Data(mut data) => match below(&mut numbers, 10) {
                0 => vec![],
                1 => vec![Packet::Data(data.clone()), Packet::Data(data)],
                _ => {
                    // Its handle stays: the controller's, not the device's.
                    let handle = [data[0], data[1]];
                    damage(&mut numbers, &mut data);
                    data.resize(data.len().max(2), 0);
                    data[..2].copy_from_slice(&handle);
                    if below(&mut numbers, 3) != 0 {
                        lengths(&mut data);
                    }
                    vec![Packet::Data(data)]
                }
            },
            packet => vec![packet],
        }
    })
}

fn any_device(numbers: &mut Numbers) -> Device {
    let mut device = match below(numbers, 4) {
        0 => Device::classic_keyboard(),
        1 => Device::mouse(),
        2 => Device::private_keyboard(),
        _ => Device { strong: true, io: 1, ..Device::classic_keyboard() },
    };
    device.trouble = [Trouble::None, Trouble::None, Trouble::None, Trouble::TypesEarly, Trouble::WrongCheck, Trouble::NoDescriptor][below(numbers, 6)];
    device.mtu = [23, 48, 185, 517, 672][below(numbers, 5)].max(if device.transport == Transport::Classic { 48 } else { 23 });
    device
}

/// Something the user or a device does.
fn anything(world: &mut World, numbers: &mut Numbers, may_pair: bool) {
    let device = world.sim.devices[below(numbers, world.sim.devices.len())].clone();
    match below(numbers, 9) {
        0 => drop(world.host.discover()),
        1 | 2 if may_pair => drop(world.host.pair(device.address, device.transport)),
        3 if may_pair && below(numbers, 4) == 0 => world.host.stop_pairing(),
        4 => {
            world.sim.leave(device.address);
            for device in &mut world.sim.devices {
                (device.answers, device.visible) = (true, true);
            }
        }
        5 => drop(world.sim.knock(device.address)),
        6 => world.sim.press(device.address, "keys"),
        7 => world.sim.move_mouse(device.address, 1, 2, 0, 1),
        8 if !may_pair => drop(world.host.connect(device.address, device.transport)),
        _ => {}
    }
    match world.host.pairing().map(|p| p.step.clone()) {
        Some(Step::Type { number, .. }) => world.sim.press(device.address, &format!("{number:06}\n")),
        Some(Step::Compare { .. } | Step::Unchecked) => {
            world.sim.agree(device.address, true);
            world.host.confirm(true);
        }
        Some(step) if step.over() => world.host.stop_pairing(),
        _ => {}
    }
}

/// What the test itself gathers isn't the host's memory.
fn tidy(world: &mut World) {
    world.sim.violations.clear();
    world.log.clear();
    world.moves.clear();
}

#[test]
fn broken_data() {
    let (mut paired, mut typed, mut most) = (0, 0, 0);
    for seed in seeds(150) {
        let used = memory(|| {
            let mut numbers = numbers(seed);
            let mut world = World::new(Sim::new(vec![any_device(&mut numbers), Device { address: Device::phone().address, ..Device::classic_keyboard() }]));
            world.host.discover();
            world.run(1500);
            world.meddle = Some(meddler(seed, 2 + below(&mut numbers, 60), false));
            for _ in 0..100 {
                anything(&mut world, &mut numbers, true);
                world.run(20 + below(&mut numbers, 200) as u64);
                // Keys come from a device that may type, or not at all.
                let down = world.keys.iter().any(|(_, report)| *report != [0; 8]);
                assert!(!down || world.kept.iter().any(|bond| bond.may_type), "seed {seed}");
                typed += world.keys.len();
                world.keys.clear();
                tidy(&mut world);
            }
            paired += world.kept.len();
        });
        most = most.max(used);
    }
    // (It gets that far at all.)
    assert!(paired > 50 && typed > 200, "{paired} paired, {typed} key reports");
    println!("{paired} paired, {typed} key reports, {most} bytes");
    assert!(most < 1 << 20, "{most} bytes");
}

#[test]
fn broken_events() {
    let mut most = 0;
    for seed in seeds(150) {
        let used = memory(|| {
            let mut numbers = numbers(seed);
            let mut world = World::new(Sim::new(vec![any_device(&mut numbers), Device::phone()]));
            world.meddle = Some(meddler(seed, 2 + below(&mut numbers, 40), true));
            // Nobody asked to pair, so whatever the events say, nothing's
            // kept and nothing's typed.
            for _ in 0..100 {
                anything(&mut world, &mut numbers, false);
                world.run(20 + below(&mut numbers, 200) as u64);
                assert!(world.keys.is_empty() && world.moves.is_empty() && world.kept.is_empty(), "seed {seed}");
                tidy(&mut world);
            }
        });
        most = most.max(used);
        // And with pairing: only that it stands.
        let used = memory(|| {
            let mut numbers = numbers(seed);
            let mut world = World::unstarted(Sim::new(vec![any_device(&mut numbers), Device::phone()]));
            world.meddle = Some(meddler(seed, 4 + below(&mut numbers, 100), true));
            world.host.start(world.now);
            for _ in 0..100 {
                anything(&mut world, &mut numbers, true);
                world.run(20 + below(&mut numbers, 200) as u64);
                world.keys.clear();
                tidy(&mut world);
            }
        });
        most = most.max(used);
    }
    println!("{most} bytes");
    assert!(most < 1 << 20, "{most} bytes");
}

#[test]
fn a_stranger_with_broken_data() {
    for seed in seeds(100) {
        let mut numbers = numbers(seed);
        let device = Device { trouble: Trouble::TypesEarly, ..if seed % 2 == 0 { Device::classic_keyboard() } else { Device::private_keyboard() } };
        let mut world = common::world_with(device.clone()).0;
        common::pair(&mut world, device.address, device.transport);
        // At the paired keyboard's address, without its key: it sends
        // whatever it likes, and types nothing.
        world.sim.leave(device.address);
        world.run(200);
        world.keys.clear();
        for device in &mut world.sim.devices {
            (device.key, device.answers, device.visible) = (None, true, true);
        }
        world.meddle = Some(meddler(seed, 1 + below(&mut numbers, 20), false));
        for _ in 0..60 {
            world.sim.knock(device.address);
            world.run(100);
            assert!(world.keys.is_empty() && !common::is_connected(&world), "seed {seed}");
        }
        assert_eq!(world.kept.len(), 1);
    }
}

#[test]
fn nonsense_for_every_reader() {
    let samples = [Device::classic_keyboard().descriptor, Device::mouse().descriptor, Device::private_keyboard().descriptor];
    let (bond, _) = {
        let (mut world, address, transport) = common::world_with(Device::private_keyboard());
        common::pair(&mut world, address, transport);
        (world.kept[0].clone(), ())
    };
    let used = memory(|| {
        for seed in seeds(30) {
            let mut numbers = numbers(seed);
            for _ in 0..200 {
                let bytes = random(&mut numbers, 90);
                hci::event(&bytes);
                records(&bytes);
                intel::version(&bytes);
                intel::vendor_event(&bytes);
                let _ = intel::ddc_commands(&bytes);
                Assembler::default().add(&bytes);
                // A right start, then nonsense.
                for code in [0x0E, 0x0F, 0x22, 0x2F, 0x3E, 0x05, 0x13] {
                    let mut event = vec![code, bytes.len() as u8];
                    event.extend_from_slice(&bytes);
                    hci::event(&event);
                }
                // Report descriptors, whole and broken, and reports for them.
                let mut descriptor = samples[below(&mut numbers, 3)].clone();
                damage(&mut numbers, &mut descriptor);
                let mut decoder = Decoder::new(&descriptor);
                let mut nonsense = Decoder::new(&bytes);
                for id in 0..4 {
                    let report = random(&mut numbers, 20);
                    decoder.read(id, &report);
                    nonsense.read(id, &report);
                }
                // What's kept, broken.
                let mut text = bond.save().into_bytes();
                damage(&mut numbers, &mut text);
                if let Some(bond) = Bond::load(&String::from_utf8_lossy(&text)) {
                    bond.services.iter().for_each(|service| drop(Decoder::new(&service.descriptor)));
                }
            }
            // Conversations: everything's an answer to something.
            let own = Address([1, 2, 3, 4, 5, 6]);
            let mut smp = Smp::start(0, (own, false), (own, true));
            let mut gatt = Gatt::discover(0);
            let (mut query, _) = Query::new();
            let mut mux = Mux::new(seed % 2 == 0, &[0x11, 0x13], 0);
            mux.open(1);
            let mut last = vec![2u8, 0, 2];
            for turn in 0..400u64 {
                let nonsense = random(&mut numbers, 30);
                let packet = [&[1 + below(&mut numbers, 14) as u8][..], &nonsense].concat();
                smp.received(&packet, &mut |bytes| bytes.fill(7));
                while smp.action().is_some() {}
                smp.decide(true);
                smp.encrypted(&mut |bytes| bytes.fill(7));
                // Mostly answers to what was asked.
                let answer = [&[if turn % 3 == 0 { nonsense.len() as u8 } else { last[0] + 1 }][..], &nonsense].concat();
                gatt.received(&answer);
                while let Some(action) = gatt.action() {
                    match action {
                        gatt::Action::Send(packet) => last = packet,
                        gatt::Action::Failed(_) => gatt = Gatt::discover(0),
                        _ => {}
                    }
                }
                let piece = [&(nonsense.len() as u16 + 1).to_be_bytes()[..], &nonsense, &[1, 9]].concat();
                let answer = [&[7][..], &(turn as u16 + 1).to_be_bytes(), &(piece.len() as u16).to_be_bytes(), &piece].concat();
                if matches!(query.received(&answer), Some(sdp::Next::Found(_) | sdp::Next::Nothing)) {
                    query = Query::new().0;
                }
                // Signalling (channel 1 or 5) with right lengths.
                let signal = [&[1 + below(&mut numbers, 0x17) as u8, 1][..], &(nonsense.len() as u16).to_le_bytes(), &nonsense].concat();
                let cid = [1u16, 5, 0x40, 0x41, 4, 6][below(&mut numbers, 6)];
                let whole = [&(signal.len() as u16).to_le_bytes()[..], &cid.to_le_bytes(), &signal].concat();
                mux.received(true, &whole);
                mux.received(turn % 5 == 0, &nonsense);
                while let Some(happened) = mux.happened() {
                    if let genesis_bluetooth::l2cap::Happened::Asked { cid, .. } = happened {
                        if turn % 2 == 0 { mux.accept(cid) } else { mux.hold(cid) }
                    }
                }
                if turn % 7 == 0 {
                    while mux.outgoing().is_some() {}
                }
                mux.tick(turn * 100);
            }
        }
    });
    println!("{used} bytes");
    assert!(used < 2 << 20, "{used} bytes");
}
