//! The hardware-free half of Wi-Fi support, for Intel's cards (the Wi-Fi 6
//! and 6E ones in most laptops since 2019). A card runs a large firmware
//! file of Intel's, which the driver loads into it and then talks to; on top
//! of that comes 802.11 itself (scanning, joining, WPA2's handshake).
//!
//! - [`chip`]: which card it is, from its PCI ID and its own registers, and
//!   which firmware file that chip runs.
//! - [`firmware`]: reading such a file (Intel's "TLV" format): its version,
//!   the card's loader, and the pieces to load into the card.
//! - [`pnvm`]: reading the radio settings file that goes with it.
//! - [`boot`]: what a driver lays out in memory to start an AX210-family
//!   card with that firmware, and reading what the card sends back.
//! - [`ieee80211`]: 802.11 frames: what routers announce, joining a
//!   network, and data frames to and from Ethernet ones.
//! - [`transport`]: commands to a running card's firmware, and what it
//!   sends back.
//! - [`tx`]: sending frames: queues, the TX command, rate control.
//! - [`setup`], [`scan`]: setting the running firmware up, and scanning.
//! - [`regulatory`]: the country's rules the firmware gives: which
//!   channels may be used, probed on, and how wide.
//! - [`join`], [`station`]: joining a network (authentication,
//!   association, WPA2), and what the firmware is told along the way.
//! - [`sha1`], [`wpa`]: WPA2-Personal: the passphrase into keys, and the
//!   4-way handshake.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod boot;
pub mod chip;
pub mod firmware;
pub mod ieee80211;
pub mod join;
pub mod pnvm;
pub mod regulatory;
pub mod scan;
pub mod setup;
pub mod sha1;
pub mod station;
pub mod transport;
pub mod tx;
pub mod wpa;