//! Screenshots: Print Screen takes the whole screen, Alt+Print Screen the
//! window in front, as PNGs in /data/Pictures (named for when they were
//! taken). Compressing a screenful takes a moment, so it's done on a thread
//! of its own; the desktop says in the island when it's saved.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use crate::sync::Mutex;
use crate::{fs, rtc, scheduler};

const FOLDER: &str = "/data/Pictures";

/// A picture waiting to be saved (0x00RRGGBB pixels), and what became of
/// the last one: where it went, or why it didn't.
static TO_SAVE: Mutex<Option<(usize, usize, Vec<u32>)>> = Mutex::new(None);
static SAVED: Mutex<Option<Result<String, String>>> = Mutex::new(None);
static SAVING: AtomicBool = AtomicBool::new(false);

/// Saves a picture `width` by `height` (0x00RRGGBB). Returns false if one's
/// still being saved (or there's no thread for it).
pub fn save(width: usize, height: usize, pixels: Vec<u32>) -> bool {
    if SAVING.swap(true, SeqCst) {
        return false;
    }
    *TO_SAVE.lock() = Some((width, height, pixels));
    match scheduler::spawn("screenshot", work, 0) {
        Some(id) => {
            scheduler::detach(id);
            true
        }
        None => {
            TO_SAVE.lock().take();
            SAVING.store(false, SeqCst);
            false
        }
    }
}

/// What became of the last screenshot, once it's saved (or not).
pub fn finished() -> Option<Result<String, String>> {
    SAVED.lock().take()
}

fn work(_: usize) {
    let Some((width, height, pixels)) = TO_SAVE.lock().take() else {
        SAVING.store(false, SeqCst);
        return;
    };
    let result = write(width, height, &pixels);
    *SAVED.lock() = Some(result);
    SAVING.store(false, SeqCst);
}

fn write(width: usize, height: usize, pixels: &[u32]) -> Result<String, String> {
    if !fs::writable("/data") {
        return Err(String::from("there's no data drive to save it on"));
    }
    if !fs::is_dir(FOLDER) {
        fs::make_dir(FOLDER).map_err(String::from)?;
    }
    let now = rtc::now();
    let stem = format!("Screenshot {}-{:02}-{:02} at {:02}.{:02}.{:02}", now.year, now.month, now.day, now.hour, now.minute, now.second);
    // Two in the same second get a number.
    let name = (1..100)
        .map(|n| if n == 1 { format!("{stem}.png") } else { format!("{stem} ({n}).png") })
        .find(|name| !fs::exists(&format!("{FOLDER}/{name}")))
        .ok_or_else(|| String::from("too many screenshots this second"))?;
    let png = genesis_image::png::encode(width, height, pixels);
    let path = format!("{FOLDER}/{name}");
    fs::write(&path, &png).map_err(String::from)?;
    Ok(path)
}
