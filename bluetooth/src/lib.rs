//! The hardware-free half of Bluetooth support. A Bluetooth controller
//! (the radio and its own processor) talks to the operating system over
//! HCI, the Host Controller Interface: commands go to it, events come
//! back, and data (ACL, for connections) goes both ways. On USB, commands
//! are control requests, events come on an interrupt endpoint, and data on
//! bulk endpoints.
//!
//! - [`hci`]: commands, events (and putting them back together from USB's
//!   pieces), and the standard ones Genesis asks first: the controller's
//!   version and address.
//! - [`intel`]: Intel's controllers (in the AX211 and most Intel Wi-Fi
//!   cards since 2019), which start in a bootloader and need their
//!   firmware sent to them: reading what they are, which firmware file
//!   that means, sending it, starting it, and its device configuration.
//!
//! What comes after (see docs/networking.md's Bluetooth plan): finding
//! devices, L2CAP, pairing, and keyboards, mice and headphones.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod hci;
pub mod intel;
