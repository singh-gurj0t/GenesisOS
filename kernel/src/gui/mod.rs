//! The graphical desktop: windows you move with the mouse, glass capsules
//! along the top either side of the Dynamic Island, the shelf, the launcher
//! the island grows into, Task Manager, a terminal window running the shell,
//! and windows for programs. Also the boot animation (`splash`).

mod anim;
mod apps;
mod assets;
pub mod client;
mod cursor;
pub mod desktop;
mod icons;
mod lock;
pub mod profile;
mod screenshot;
pub mod settings;
pub mod splash;
pub mod surface;
mod taskman;
mod theme;
mod wallpaper;
mod wayland;

use alloc::boxed::Box;

use crate::scheduler;

/// Starts the desktop. The console moves into the terminal window right
/// away, so nothing printed after this is lost; the desktop then runs in a
/// thread of its own.
pub fn start() {
    let desktop = Box::new(desktop::Desktop::new());
    let desktop = Box::into_raw(desktop) as usize;
    match scheduler::spawn("desktop", desktop::run, desktop) {
        Some(id) => scheduler::detach(id),
        None => drop(unsafe { Box::from_raw(desktop as *mut desktop::Desktop) }),
    }
    // Linux programs' windows (see wayland/).
    wayland::start();
}
