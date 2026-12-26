//! Paired devices: what's kept of each, so it comes back by itself. The
//! kernel keeps them in the keychain, as text; that's sealed, as it holds
//! their keys.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::bytes::{Address, clean_name};
use crate::crypto;
use crate::devices::{Kind, Transport};
use crate::gatt::{Report, Service};

#[derive(Clone, PartialEq, Eq)]
pub struct Bond {
    /// Its own address (not the private ones it may change through), and
    /// whether it's a random one.
    pub address: Address,
    pub random: bool,
    pub transport: Transport,
    pub name: String,
    pub kind: Kind,
    /// The link key (classic) or long-term key (Low Energy), as commands
    /// take it.
    pub key: [u8; 16],
    /// Pairing showed it to be the device the user meant (a number was
    /// typed or compared).
    pub authenticated: bool,
    /// A classic device paired with P-256, whose connections are then to be
    /// encrypted with AES-CCM and nothing less.
    pub strong: bool,
    /// Its key presses are taken: it's authenticated, or the user said it's
    /// all right without.
    pub may_type: bool,
    /// The key its private addresses are made with (most significant byte
    /// first).
    pub identity: Option<[u8; 16]>,
    /// What it sends: its report descriptors, and on Low Energy where each
    /// report is.
    pub services: Vec<Service>,
}

/// (Without its keys: they don't belong in a log.)
impl fmt::Debug for Bond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bond({:?} {:?} {:?})", self.transport, self.address, self.kind)
    }
}

const KINDS: [Kind; 5] = [Kind::Keyboard, Kind::Mouse, Kind::KeyboardAndMouse, Kind::OtherInput, Kind::Other];

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

impl Bond {
    /// As text: a line for each thing, its name first.
    pub fn save(&self) -> String {
        let flag = |on: bool| if on { "yes" } else { "no" };
        let mut text = format!(
            "address {}\nrandom {}\ntransport {}\nname {}\nkind {}\nkey {}\nauthenticated {}\nstrong {}\ntypes {}\n",
            self.address,
            flag(self.random),
            if self.transport == Transport::Classic { "classic" } else { "low-energy" },
            self.name,
            self.kind.name(),
            to_hex(&self.key),
            flag(self.authenticated),
            flag(self.strong),
            flag(self.may_type),
        );
        if let Some(identity) = &self.identity {
            text.push_str(&format!("identity {}\n", to_hex(identity)));
        }
        for service in &self.services {
            text.push_str(&format!("service {}", to_hex(&service.descriptor)));
            for Report { attribute, id, settings } in &service.reports {
                text.push_str(&format!(" {attribute},{id},{settings}"));
            }
            text.push('\n');
        }
        text
    }

    /// Reads what [`Bond::save`] wrote.
    pub fn load(text: &str) -> Option<Bond> {
        let value = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' '));
        let key = |name: &str| value(name).and_then(from_hex).and_then(|bytes| bytes.try_into().ok());
        Some(Bond {
            address: Address::parse(value("address")?)?,
            random: value("random") == Some("yes"),
            transport: match value("transport")? {
                "classic" => Transport::Classic,
                "low-energy" => Transport::LowEnergy,
                _ => return None,
            },
            name: clean_name(value("name").unwrap_or("").as_bytes()),
            kind: KINDS.into_iter().find(|kind| value("kind") == Some(kind.name())).unwrap_or_default(),
            key: key("key")?,
            authenticated: value("authenticated") == Some("yes"),
            strong: value("strong") == Some("yes"),
            may_type: value("types") == Some("yes"),
            identity: key("identity"),
            services: text.lines().filter_map(|line| service(line.strip_prefix("service ")?)).take(8).collect(),
        })
    }

    /// What it's called: its name, or its address.
    pub fn title(&self) -> String {
        if self.name.is_empty() { self.address.to_string() } else { self.name.clone() }
    }

    /// Whether a device at `address` is (or says it is) this one: by its
    /// own address, or a private one made with its identity key.
    pub fn is(&self, address: Address, random: bool, transport: Transport) -> bool {
        if self.transport != transport {
            return false;
        }
        if self.address == address && self.random == random {
            return true;
        }
        let [a, b, c, d, e, f] = address.0;
        random && address.is_resolvable() && self.identity.is_some_and(|key| crypto::ah(&key, [f, e, d]) == [c, b, a])
    }
}

/// A service, as [`Bond::save`] writes it: its descriptor, then each
/// report's numbers.
fn service(line: &str) -> Option<Service> {
    let mut words = line.split(' ');
    let descriptor = from_hex(words.next()?)?;
    let report = |word: &str| {
        let mut numbers = word.split(',').map(|number| number.parse::<u16>().ok());
        let (attribute, id, settings) = (numbers.next()??, numbers.next()??, numbers.next()??);
        Some(Report { attribute, id: id as u8, settings })
    };
    Some(Service { descriptor, reports: words.filter_map(report).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bond() -> Bond {
        Bond {
            address: Address::parse("02:22:33:44:55:66").unwrap(),
            random: false,
            transport: Transport::LowEnergy,
            name: "A keyboard, with a name".into(),
            kind: Kind::KeyboardAndMouse,
            key: core::array::from_fn(|i| i as u8 * 17),
            authenticated: true,
            strong: false,
            may_type: true,
            identity: Some([0xEC, 0x02, 0x34, 0xA3, 0x57, 0xC8, 0xAD, 0x05, 0x34, 0x10, 0x10, 0xA6, 0x0A, 0x39, 0x7D, 0x9B]),
            services: Vec::from([
                Service { descriptor: Vec::from([5, 1, 9, 6]), reports: Vec::from([Report { attribute: 20, id: 1, settings: 21 }, Report { attribute: 24, id: 2, settings: 25 }]) },
                Service { descriptor: Vec::from([5, 7]), reports: Vec::new() },
            ]),
        }
    }

    #[test]
    fn kept_as_text() {
        let bond = bond();
        assert_eq!(Bond::load(&bond.save()), Some(bond.clone()));
        let nameless = Bond { name: String::new(), identity: None, transport: Transport::Classic, random: true, ..bond };
        assert_eq!(Bond::load(&nameless.save()), Some(nameless.clone()));
        assert_eq!(nameless.title(), "02:22:33:44:55:66");
        // Without its key it's nothing.
        assert_eq!(Bond::load(&nameless.save().replace("key ", "kex ")), None);
        assert_eq!(Bond::load(""), None);
        assert!(!format!("{nameless:?}").contains("1122"));
    }

    #[test]
    fn known_by_a_private_address() {
        // The specification's sample identity key, and a private address
        // made with it (volume 3, part H, appendix D.7).
        let bond = bond();
        let private = Address::parse("70:81:94:0d:fb:aa").unwrap();
        assert!(bond.is(private, true, Transport::LowEnergy));
        assert!(!bond.is(private, false, Transport::LowEnergy));
        assert!(!bond.is(Address::parse("70:81:94:0d:fb:ab").unwrap(), true, Transport::LowEnergy));
        assert!(bond.is(bond.address, false, Transport::LowEnergy));
        assert!(!bond.is(bond.address, false, Transport::Classic));
    }
}
