//! The hardware-free half of Genesis's touchpad support.
//!
//! - [`report`] reads HID report descriptors: the description every HID
//!   device (keyboard, mouse, touchpad) gives of the reports it sends.
//! - [`touchpad`] finds a touchpad's reports in one, decodes them, and turns
//!   fingers into pointer movement, taps, clicks and scrolling.
//! - [`acpi`] looks through the firmware's ACPI tables for touchpads that
//!   speak HID over I2C, and where they are.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod acpi;
pub mod report;
pub mod touchpad;
