//! Pairing with Low Energy devices: the Security Manager Protocol (Core
//! 5.4, volume 3, part H), from the side that starts it, with LE Secure
//! Connections only. The older pairing's keys can be worked out by whoever
//! listens, so a device that only knows that is turned down; so are keys
//! shorter than 16 bytes.
//!
//! [`Smp`] is one pairing, with no I/O: packets go in, [`Action`]s come out.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::bytes::{Address, Reader};
use crate::crypto::{self, FullAddress, KeyPair, reversed, same, x_of};

// Packets: their codes.
const REQUEST: u8 = 0x01;
const RESPONSE: u8 = 0x02;
const CONFIRM: u8 = 0x03;
const RANDOM: u8 = 0x04;
const FAILED: u8 = 0x05;
const IDENTITY: u8 = 0x08;
const IDENTITY_ADDRESS: u8 = 0x09;
const SECURITY_REQUEST: u8 = 0x0B;
const PUBLIC_KEY: u8 = 0x0C;
const CHECK: u8 = 0x0D;
const KEYPRESS: u8 = 0x0E;

/// What this PC can do: show a number, and take a yes or no.
pub const DISPLAY_YES_NO: u8 = 0x01;
/// What a device may be able to do.
const KEYBOARD_ONLY: u8 = 0x02;
const KEYBOARD_DISPLAY: u8 = 0x04;

/// What's asked for: keys that are kept (1), a check that nobody's in
/// between (4), Secure Connections (8).
const REQUIREMENTS: u8 = 0x0D;
const SECURE_CONNECTIONS: u8 = 0x08;
/// The key it has to be: 16 bytes.
const KEY_SIZE: u8 = 16;
/// Handed over at the end: a device's identity key and address.
const IDENTITY_KEY: u8 = 0x02;

/// A device has 30 seconds to answer (the user, too).
const ANSWER_MS: u64 = 30_000;
/// How long to wait for the identity it said it'd give.
const IDENTITY_MS: u64 = 3_000;
/// The rounds a passkey is shown to be known in: a bit in each.
const ROUNDS: u8 = 20;

/// Why a pairing failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    PasskeyEntry,
    /// It can't do Secure Connections.
    OldPairing,
    Confirm,
    ShortKey,
    Unspecified,
    /// Packets that make no sense.
    Parameters,
    /// Its key isn't a point on the curve, or isn't its own; or the last
    /// check failed.
    Key,
    Mismatch,
    /// The device ended it, saying this.
    Theirs(u8),
    /// It stopped answering, or the user did.
    Slow,
}

impl Why {
    /// For the user, after "Couldn't pair: ".
    pub fn text(self) -> &'static str {
        match self {
            Why::OldPairing | Why::Theirs(0x03) => "it only knows the older kind of pairing, which isn't safe",
            Why::ShortKey => "it wants to use a key that's too short to be safe",
            Why::Key => "its key isn't a proper one",
            Why::Confirm | Why::Mismatch | Why::Theirs(0x04 | 0x0B) => "the numbers didn't match",
            Why::PasskeyEntry | Why::Theirs(0x01) => "the number wasn't typed",
            Why::Theirs(0x0C) => "it says the numbers aren't the same",
            Why::Theirs(0x05) => "it doesn't take pairing now",
            Why::Theirs(0x09) => "it wants a while before the next try",
            Why::Slow => "it took too long",
            _ => "something went wrong",
        }
    }

    /// What the device is told.
    fn code(self) -> u8 {
        match self {
            Why::PasskeyEntry => 0x01,
            Why::OldPairing => 0x03,
            Why::Confirm => 0x04,
            Why::ShortKey => 0x06,
            Why::Parameters => 0x0A,
            Why::Key => 0x0B,
            Why::Mismatch => 0x0C,
            Why::Unspecified | Why::Theirs(_) | Why::Slow => 0x08,
        }
    }
}

/// What's to be done.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    Send(Vec<u8>),
    /// The user is to type this number on the device.
    Type(u32),
    /// The user has typed this many digits of it.
    Typed(u8),
    /// The user is asked whether the device shows this number:
    /// [`Smp::decide`].
    Compare(u32),
    /// There's no way to check who the device is: whether that's all right
    /// is to be decided ([`Smp::decide`]).
    Unchecked,
    /// The connection's to be encrypted with this key; [`Smp::encrypted`]
    /// when it is.
    Encrypt([u8; 16]),
    /// It's all done.
    Done(Paired),
    Failed(Why),
}

/// What a pairing made.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Paired {
    /// The long-term key, as commands take it.
    pub key: [u8; 16],
    /// The device was shown to be the one the user means.
    pub authenticated: bool,
    /// The key its private addresses are made with (most significant byte
    /// first), and its own address (and whether it's random).
    pub identity: Option<([u8; 16], Address, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Method {
    JustWorks,
    Compare,
    Passkey,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Asked,
    /// Our public key's sent.
    Keys,
    /// Waiting for its promise of a random number, then the number.
    Promise,
    Revealed,
    /// Waiting for whoever decides.
    Deciding,
    /// Our last check's sent.
    Checking,
    Encrypting,
    /// Encrypted: its identity is to come.
    Identity,
    Over,
}

pub struct Smp {
    now: u64,
    since: u64,
    stage: Stage,
    method: Method,
    actions: VecDeque<Action>,
    ours: FullAddress,
    theirs: FullAddress,
    /// The device's authentication requirements, out-of-band flag, and
    /// input and output, as it said them.
    their_io: [u8; 3],
    gives_identity: bool,
    pair: Option<KeyPair>,
    our_x: [u8; 32],
    their_x: [u8; 32],
    secret: [u8; 32],
    /// The random numbers of the round it's in, and its promise.
    our_random: [u8; 16],
    their_random: [u8; 16],
    promise: [u8; 16],
    passkey: u32,
    round: u8,
    typed: u8,
    /// The keys made: for the last check, and the long-term one.
    keys: ([u8; 16], [u8; 16]),
    identity_key: Option<[u8; 16]>,
    /// Its identity, if that came before the news that the connection's
    /// encrypted (they come from the controller separate ways). Sent by
    /// someone else before then, the worst it does is that the device
    /// isn't known again.
    early: Vec<Vec<u8>>,
}

fn full(address: Address, random: bool) -> FullAddress {
    let [a, b, c, d, e, f] = address.big_endian();
    [random as u8, a, b, c, d, e, f]
}

impl Smp {
    /// Starts pairing: `ours` and `theirs` are the addresses the connection
    /// was made with, and whether they're random ones.
    pub fn start(now: u64, ours: (Address, bool), theirs: (Address, bool)) -> Smp {
        let mut smp = Smp {
            now,
            since: now,
            stage: Stage::Asked,
            method: Method::JustWorks,
            actions: VecDeque::new(),
            ours: full(ours.0, ours.1),
            theirs: full(theirs.0, theirs.1),
            their_io: [0; 3],
            gives_identity: false,
            pair: None,
            our_x: [0; 32],
            their_x: [0; 32],
            secret: [0; 32],
            our_random: [0; 16],
            their_random: [0; 16],
            promise: [0; 16],
            passkey: 0,
            round: 0,
            typed: 0,
            keys: ([0; 16], [0; 16]),
            identity_key: None,
            early: Vec::new(),
        };
        // No out-of-band data; nothing handed over from here, and its
        // identity from there.
        smp.send(REQUEST, &[DISPLAY_YES_NO, 0, REQUIREMENTS, KEY_SIZE, 0, IDENTITY_KEY]);
        smp
    }

    pub fn action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }

    fn send(&mut self, code: u8, data: &[u8]) {
        self.since = self.now;
        self.actions.push_back(Action::Send([&[code][..], data].concat()));
    }

    /// Ends it, telling the device why (unless it was the device that did,
    /// or it no longer answers).
    fn fail(&mut self, why: Why) {
        if self.stage == Stage::Over {
            return;
        }
        if !matches!(why, Why::Theirs(_)) {
            self.send(FAILED, &[why.code()]);
        }
        self.stage = Stage::Over;
        self.actions.push_back(Action::Failed(why));
    }

    pub fn tick(&mut self, now: u64) {
        self.now = now;
        match self.stage {
            Stage::Over => {}
            // (It said it would, and didn't: it does without.)
            Stage::Identity if now - self.since > IDENTITY_MS => self.done(None),
            _ if now - self.since > ANSWER_MS => self.fail(Why::Slow),
            _ => {}
        }
    }

    /// A packet from the device.
    pub fn received(&mut self, packet: &[u8], random: &mut dyn FnMut(&mut [u8])) {
        let Some((&code, data)) = packet.split_first() else { return };
        match (code, self.stage) {
            (_, Stage::Over) => {}
            (FAILED, _) => self.fail(Why::Theirs(data.first().copied().unwrap_or(0x08))),
            // It asks for what's being done already.
            (SECURITY_REQUEST, _) => {}
            (KEYPRESS, _) => self.keypress(data.first().copied()),
            (RESPONSE, Stage::Asked) => self.response(data, random),
            (PUBLIC_KEY, Stage::Keys) => self.public_key(data, random),
            (CONFIRM, Stage::Promise) => match data.try_into() {
                Ok(promise) => {
                    self.promise = reversed(promise);
                    self.stage = Stage::Revealed;
                    let ours = reversed(&self.our_random);
                    self.send(RANDOM, &ours);
                }
                Err(_) => self.fail(Why::Parameters),
            },
            (RANDOM, Stage::Revealed) => match data.try_into() {
                Ok(theirs) => {
                    self.their_random = reversed(theirs);
                    self.revealed(random);
                }
                Err(_) => self.fail(Why::Parameters),
            },
            (CHECK, Stage::Checking) => match <&[u8; 16]>::try_from(data) {
                Ok(check) => self.checked(&reversed(check)),
                Err(_) => self.fail(Why::Parameters),
            },
            (IDENTITY, Stage::Identity) => self.identity_key = data.try_into().ok().map(reversed),
            (IDENTITY_ADDRESS, Stage::Identity) => {
                let mut r = Reader::new(data);
                let (kind, address) = (r.u8(), r.address());
                let identity = match (self.identity_key, kind, address) {
                    (Some(key), Some(kind @ 0..=1), Some(address)) => Some((key, address, kind == 1)),
                    _ => None,
                };
                self.done(identity);
            }
            (IDENTITY | IDENTITY_ADDRESS, Stage::Encrypting) if self.early.len() < 2 => self.early.push(packet.to_vec()),
            // Other keys aren't asked for.
            (_, Stage::Identity) => {}
            _ => self.fail(Why::Unspecified),
        }
    }

    fn response(&mut self, data: &[u8], random: &mut dyn FnMut(&mut [u8])) {
        let &[io, out_of_band, requirements, key_size, given, taken] = data else { return self.fail(Why::Parameters) };
        if io > KEYBOARD_DISPLAY || out_of_band > 1 || given != 0 || taken & !IDENTITY_KEY != 0 {
            return self.fail(Why::Parameters);
        }
        if requirements & SECURE_CONNECTIONS == 0 {
            return self.fail(Why::OldPairing);
        }
        if key_size != KEY_SIZE {
            return self.fail(if key_size < KEY_SIZE { Why::ShortKey } else { Why::Parameters });
        }
        self.their_io = [requirements, out_of_band, io];
        self.gives_identity = taken & IDENTITY_KEY != 0;
        // (Table 2.8, for a side that shows a number and takes a yes or
        // no. We asked for a check, so what it asks doesn't matter.)
        self.method = match io {
            KEYBOARD_ONLY => Method::Passkey,
            DISPLAY_YES_NO | KEYBOARD_DISPLAY => Method::Compare,
            _ => Method::JustWorks,
        };
        let pair = KeyPair::new(random);
        self.our_x = x_of(&pair.public);
        let mut packet = [0u8; 64];
        for (half, out) in pair.public.chunks(32).zip(packet.chunks_mut(32)) {
            out.iter_mut().zip(half.iter().rev()).for_each(|(o, b)| *o = *b);
        }
        self.pair = Some(pair);
        self.stage = Stage::Keys;
        self.send(PUBLIC_KEY, &packet);
    }

    fn public_key(&mut self, data: &[u8], random: &mut dyn FnMut(&mut [u8])) {
        let Ok(theirs) = <&[u8; 64]>::try_from(data) else { return self.fail(Why::Parameters) };
        let mut public = [0u8; 64];
        for (half, out) in theirs.chunks(32).zip(public.chunks_mut(32)) {
            out.iter_mut().zip(half.iter().rev()).for_each(|(o, b)| *o = *b);
        }
        self.their_x = x_of(&public);
        // Our own key sent back would let a device that doesn't know the
        // passkey seem to (CVE-2020-26558); the debug key's secret half is
        // known to everyone.
        if self.their_x == self.our_x || self.their_x == crypto::DEBUG_X {
            return self.fail(Why::Key);
        }
        // (The pair is used once: another pairing has another.)
        let Some(secret) = self.pair.take().and_then(|pair| pair.shared(&public)) else { return self.fail(Why::Key) };
        self.secret = secret;
        random(&mut self.our_random);
        self.stage = Stage::Promise;
        if self.method == Method::Passkey {
            self.passkey = passkey(random);
            self.actions.push_back(Action::Type(self.passkey));
            self.promise_ours();
        }
        // (Otherwise only the device promises its number.)
        self.since = self.now;
    }

    /// In a passkey's round: our promise, over this round's bit of it.
    fn promise_ours(&mut self) {
        let promise = crypto::f4(&self.our_x, &self.their_x, &self.our_random, self.bit());
        self.send(CONFIRM, &reversed(&promise));
    }

    /// The passkey's bit in this round, as it's promised (0 without one).
    fn bit(&self) -> u8 {
        if self.method == Method::Passkey { 0x80 | (self.passkey >> self.round & 1) as u8 } else { 0 }
    }

    /// The device's random number is known: it must be what it promised.
    fn revealed(&mut self, random: &mut dyn FnMut(&mut [u8])) {
        let promised = crypto::f4(&self.their_x, &self.our_x, &self.their_random, self.bit());
        if !same(&promised, &self.promise) {
            return self.fail(Why::Confirm);
        }
        match self.method {
            Method::Passkey if self.round + 1 < ROUNDS => {
                self.round += 1;
                random(&mut self.our_random);
                self.stage = Stage::Promise;
                self.promise_ours();
            }
            Method::Passkey => self.check(),
            Method::Compare | Method::JustWorks => {
                self.stage = Stage::Deciding;
                self.since = self.now;
                self.actions.push_back(if self.method == Method::Compare {
                    Action::Compare(crypto::g2(&self.our_x, &self.their_x, &self.our_random, &self.their_random))
                } else {
                    Action::Unchecked
                });
            }
        }
    }

    /// Whether the numbers are the same, or it's all right without a check.
    pub fn decide(&mut self, yes: bool) {
        if self.stage == Stage::Deciding {
            if yes { self.check() } else { self.fail(Why::Mismatch) }
        }
    }

    /// Ends it from here.
    pub fn stop(&mut self) {
        self.fail(if self.method == Method::Passkey { Why::PasskeyEntry } else { Why::Unspecified });
    }

    /// The passkey as the last check has it (0 without one).
    fn passkey_block(&self) -> [u8; 16] {
        (self.passkey as u128).to_be_bytes()
    }

    /// Makes the keys, and sends our last check.
    fn check(&mut self) {
        self.keys = crypto::f5(&self.secret, &self.our_random, &self.their_random, &self.ours, &self.theirs);
        let io = [REQUIREMENTS, 0, DISPLAY_YES_NO];
        let check = crypto::f6(&self.keys.0, &self.our_random, &self.their_random, &self.passkey_block(), io, &self.ours, &self.theirs);
        self.stage = Stage::Checking;
        self.send(CHECK, &reversed(&check));
    }

    fn checked(&mut self, theirs: &[u8; 16]) {
        let expected = crypto::f6(&self.keys.0, &self.their_random, &self.our_random, &self.passkey_block(), self.their_io, &self.theirs, &self.ours);
        if !same(&expected, theirs) {
            return self.fail(Why::Key);
        }
        self.stage = Stage::Encrypting;
        self.since = self.now;
        self.actions.push_back(Action::Encrypt(reversed(&self.keys.1)));
    }

    /// The connection's encrypted with the new key.
    pub fn encrypted(&mut self, random: &mut dyn FnMut(&mut [u8])) {
        if self.stage != Stage::Encrypting {
            return;
        }
        self.since = self.now;
        if self.gives_identity {
            self.stage = Stage::Identity;
            for packet in core::mem::take(&mut self.early) {
                self.received(&packet, random);
            }
        } else {
            self.done(None);
        }
    }

    fn done(&mut self, identity: Option<([u8; 16], Address, bool)>) {
        self.stage = Stage::Over;
        self.actions.push_back(Action::Done(Paired {
            key: reversed(&self.keys.1),
            authenticated: self.method != Method::JustWorks,
            identity,
        }));
    }

    fn keypress(&mut self, kind: Option<u8>) {
        if self.method == Method::Passkey && matches!(self.stage, Stage::Promise) {
            self.since = self.now;
            self.typed = typed(self.typed, kind.unwrap_or(0));
            self.actions.push_back(Action::Typed(self.typed));
        }
    }
}

/// Six digits, each as likely as another.
fn passkey(random: &mut dyn FnMut(&mut [u8])) -> u32 {
    loop {
        let mut bytes = [0u8; 4];
        random(&mut bytes);
        // 20 bits hold up to 1,048,575: those past 999,999 are tried again.
        let number = u32::from_le_bytes(bytes) & 0xF_FFFF;
        if number < 1_000_000 {
            return number;
        }
    }
}

/// How many digits are typed after a keypress notification: 1 is a digit
/// typed, 2 one rubbed out, 3 all of them.
pub fn typed(typed: u8, kind: u8) -> u8 {
    match kind {
        1 => (typed + 1).min(6),
        2 => typed.saturating_sub(1),
        0 | 3 => 0,
        _ => typed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn numbers() -> impl FnMut(&mut [u8]) {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        move |bytes: &mut [u8]| {
            for byte in bytes {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *byte = state as u8;
            }
        }
    }

    fn sent(smp: &mut Smp) -> Vec<Vec<u8>> {
        core::iter::from_fn(|| smp.action()).filter_map(|action| if let Action::Send(packet) = action { Some(packet) } else { None }).collect()
    }

    fn wire(public: &[u8; 64]) -> Vec<u8> {
        public.chunks(32).flat_map(|half| half.iter().rev().copied()).collect()
    }

    fn packet(code: u8, data: &[u8]) -> Vec<u8> {
        [&[code][..], data].concat()
    }

    /// A pairing with a device that can do `io`, up to where both have
    /// sent their public keys; and both keys' x coordinates.
    fn keys_sent(io: u8, random: &mut dyn FnMut(&mut [u8])) -> (Smp, [u8; 32], [u8; 32]) {
        let ours = (Address::parse("02:00:5e:00:53:01").unwrap(), false);
        let theirs = (Address::parse("c2:22:33:44:55:66").unwrap(), true);
        let mut smp = Smp::start(0, ours, theirs);
        assert_eq!(sent(&mut smp), [vec![REQUEST, 1, 0, 0x0D, 16, 0, 2]]);
        smp.received(&[RESPONSE, io, 0, 0x0D, 16, 0, 0], random);
        let key = sent(&mut smp).remove(0);
        assert_eq!((key[0], key.len()), (PUBLIC_KEY, 65));
        let our_x = core::array::from_fn(|i| key[32 - i]);
        let pair = KeyPair::from_secret([0x11; 32]).unwrap();
        smp.received(&packet(PUBLIC_KEY, &wire(&pair.public)), random);
        (smp, our_x, x_of(&pair.public))
    }

    #[test]
    fn a_device_must_reveal_what_it_promised() {
        for io in [3, DISPLAY_YES_NO] {
            for changed in [false, true] {
                let random = &mut numbers();
                let (mut smp, our_x, their_x) = keys_sent(io, random);
                let number = [0x33; 16];
                smp.received(&packet(CONFIRM, &reversed(&crypto::f4(&their_x, &our_x, &number, 0))), random);
                assert_eq!(sent(&mut smp).len(), 1);
                smp.received(&packet(RANDOM, &if changed { [0x34; 16] } else { number }), random);
                let next = smp.action();
                match (changed, io) {
                    (true, _) => assert_eq!((next, smp.action()), (Some(Action::Send(vec![FAILED, 0x04])), Some(Action::Failed(Why::Confirm)))),
                    (false, 3) => assert_eq!(next, Some(Action::Unchecked)),
                    (false, _) => assert!(matches!(next, Some(Action::Compare(0..=999_999)))),
                }
            }
        }
    }

    #[test]
    fn a_passkey_is_shown_to_be_known_bit_by_bit() {
        // A device that knows it but for one bit gets as far as that bit.
        for wrong_at in [None, Some(0), Some(7), Some(19)] {
            let random = &mut numbers();
            let (mut smp, our_x, their_x) = keys_sent(KEYBOARD_ONLY, random);
            let Some(Action::Type(passkey)) = smp.action() else { panic!() };
            assert!(passkey < 1_000_000);
            let typed = passkey ^ wrong_at.map_or(0, |bit| 1 << bit);
            for round in 0..20 {
                let ours = sent(&mut smp);
                assert_eq!((ours.len(), ours[0][0]), (1, CONFIRM), "round {round}");
                let number = [round as u8 + 1; 16];
                let promise = crypto::f4(&their_x, &our_x, &number, 0x80 | (typed >> round & 1) as u8);
                smp.received(&packet(CONFIRM, &reversed(&promise)), random);
                let ours = sent(&mut smp);
                assert_eq!(ours[0][0], RANDOM);
                smp.received(&packet(RANDOM, &number), random);
                if wrong_at == Some(round) {
                    assert_eq!((smp.action(), smp.action()), (Some(Action::Send(vec![FAILED, 0x04])), Some(Action::Failed(Why::Confirm))));
                    break;
                }
            }
            if wrong_at.is_none() {
                assert_eq!(sent(&mut smp)[0][0], CHECK);
            }
        }
    }

    #[test]
    fn packets_out_of_turn() {
        // Each code first thing: only an answer to the request is taken.
        for code in 0..=0x10u8 {
            let random = &mut numbers();
            let mut smp = Smp::start(0, (Address::default(), false), (Address::default(), true));
            sent(&mut smp);
            smp.received(&[code], random);
            smp.received(&[], random);
            let ended = core::iter::from_fn(|| smp.action()).any(|action| matches!(action, Action::Failed(_)));
            assert_eq!(ended, !matches!(code, SECURITY_REQUEST | KEYPRESS), "{code:#x}");
        }
        // An identity before anything's agreed is nothing.
        let random = &mut numbers();
        let (mut smp, ..) = keys_sent(3, random);
        smp.received(&packet(IDENTITY, &[1; 16]), random);
        assert!(core::iter::from_fn(|| smp.action()).any(|action| action == Action::Failed(Why::Unspecified)));
    }
}
