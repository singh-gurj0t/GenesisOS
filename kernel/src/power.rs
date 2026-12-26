//! Turning the computer off and restarting it. Whatever the disks still
//! hold in their write caches is stored first, so nothing saved is lost.

use crate::{acpi, console, cpu, scheduler, storage};

/// Turns the computer off.
pub fn shut_down() -> ! {
    storage::flush_all();
    crate::gpu::give_screen_back();
    acpi::power_off();
    // The firmware didn't say how, or it didn't work: the user has to.
    scheduler::sleep(500);
    console::emergency(format_args!("\nIt's now safe to turn off your computer.\n"));
    cpu::halt_forever()
}

/// Restarts the computer.
pub fn restart() -> ! {
    storage::flush_all();
    crate::gpu::give_screen_back();
    cpu::reboot()
}