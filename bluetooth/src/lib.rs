//! The hardware-free half of Bluetooth support. A Bluetooth controller
//! (the radio and its own processor) talks to the operating system over
//! HCI, the Host Controller Interface: commands go to it, events come
//! back, and data (ACL, for connections) goes both ways. On USB, commands
//! are control requests, events come on an interrupt endpoint, and data on
//! bulk endpoints.
//!
//! - [`hci`]: commands and events, and putting them (and data) back
//!   together from USB's pieces.
//! - [`intel`]: Intel's controllers (in the AX211 and most Intel Wi-Fi
//!   cards since 2019), which start in a bootloader and need their
//!   firmware sent to them: reading what they are, which firmware file
//!   that means, sending it, starting it, and its device configuration.
//! - [`devices`]: what devices say about themselves (name, kind, signal),
//!   and the list of what's around.
//! - [`l2cap`]: channels over a connection.
//! - [`host`]: everything above the controller, as one state machine:
//!   setting the controller up, finding devices, connections and the data
//!   on them, pairing, and paired devices coming back.
//! - [`smp`]: pairing with Low Energy devices, and [`crypto`], the key
//!   functions it uses; [`bond`], what's kept of a paired device.
//! - [`sdp`] and [`gatt`]: asking a keyboard or mouse what its reports look
//!   like, on classic and on Low Energy; [`input`], reading them.
//! - [`sim`]: a simulated controller with simulated devices, for the tests
//!   and for trying Bluetooth where there's none (QEMU).
//!
//! What devices send is never trusted: it's read with [`bytes`], which
//! doesn't index past an end, and every list has a most it can hold.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod bond;
pub mod bytes;
pub mod crypto;
pub mod devices;
pub mod gatt;
pub mod hci;
pub mod host;
pub mod input;
pub mod intel;
pub mod l2cap;
pub mod sdp;
pub mod sim;
pub mod smp;

pub use bytes::Address;
pub use host::Host;
