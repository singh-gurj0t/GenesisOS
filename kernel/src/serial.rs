//! Driver for the COM1 serial port (a 16550 UART).
//!
//! Text written here shows up on the host PC, which lets us see kernel
//! output even when the screen is broken.

use core::fmt::{self, Write};

use crate::cpu::{inb, outb};

const COM1: u16 = 0x3F8;

// Register offsets from the port base.
const DATA: u16 = 0;
const INTERRUPT_ENABLE: u16 = 1;
const FIFO_CONTROL: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

const TRANSMIT_EMPTY: u8 = 0x20;

/// Sets COM1 to 115200 baud, 8 data bits, no parity, 1 stop bit.
pub fn init() {
    unsafe {
        outb(COM1 + INTERRUPT_ENABLE, 0x00);
        outb(COM1 + LINE_CONTROL, 0x80); // expose the baud-rate divisor registers
        outb(COM1 + DATA, 0x01); // divisor 1 = 115200 baud (low byte)
        outb(COM1 + INTERRUPT_ENABLE, 0x00); // (high byte)
        outb(COM1 + LINE_CONTROL, 0x03); // 8N1, hide the divisor registers again
        outb(COM1 + FIFO_CONTROL, 0xC7); // enable and clear the FIFOs
        outb(COM1 + MODEM_CONTROL, 0x03); // data terminal ready + request to send
    }
}

fn write_byte(byte: u8) {
    unsafe {
        while inb(COM1 + LINE_STATUS) & TRANSMIT_EMPTY == 0 {}
        outb(COM1 + DATA, byte);
    }
}

struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                write_byte(b'\r');
            }
            write_byte(byte);
        }
        Ok(())
    }
}

pub fn write_fmt(args: fmt::Arguments) {
    let _ = Serial.write_fmt(args);
}
