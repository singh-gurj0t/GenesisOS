//! The hardware-free start of Wi-Fi support, for Intel's cards (the Wi-Fi 6
//! and 6E ones in most laptops since 2019). There's no driver yet: a card
//! runs a large firmware file of Intel's, which the driver loads into it and
//! then talks to; on top of that comes 802.11 itself (scanning, joining,
//! WPA2's handshake). This is the first step:
//!
//! - [`chip`]: which card it is, from its PCI ID and its own registers, and
//!   which firmware file that chip runs.
//! - [`firmware`]: reading such a file (Intel's "TLV" format): its version,
//!   the card's loader, and the pieces to load into the card.
//! - [`pnvm`]: reading the radio settings file that goes with it.
//! - [`boot`]: what a driver lays out in memory to start an AX210-family
//!   card with that firmware, and reading what the card sends back.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod boot;
pub mod chip;
pub mod firmware;
pub mod pnvm;