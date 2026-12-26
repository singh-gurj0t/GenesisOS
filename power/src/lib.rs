//! Power management's hardware-free half: what Genesis tells devices so
//! they use less power, worked out from what they say about themselves.
//!
//! - [`nvme`]: an NVMe drive's autonomous power state transitions (APST):
//!   which of its low-power states it may drop into by itself after how
//!   long idle, as Linux works it out.

#![cfg_attr(not(test), no_std)]

pub mod nvme;
