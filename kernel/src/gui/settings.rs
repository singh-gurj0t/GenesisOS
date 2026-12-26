//! The user's settings: how the desktop looks and behaves. They're kept in
//! /data/genesis/settings.txt as "name=value" lines, read when the desktop
//! starts, and changed by the Settings app through a system call; the
//! desktop applies changes as they come.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::sync::Mutex;
use super::theme::{Accent, Appearance};
use super::wallpaper::Scene;
use crate::fs;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PointerSpeed {
    Slow,
    Normal,
    Fast,
}

impl PointerSpeed {
    /// How far the pointer moves for each step of the mouse, as a fraction.
    pub fn factor(self) -> (i32, i32) {
        match self {
            PointerSpeed::Slow => (3, 5),
            PointerSpeed::Normal => (1, 1),
            PointerSpeed::Fast => (8, 5),
        }
    }
}

/// When the battery saver is on (see `energy`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Saver {
    Off,
    /// On battery, once it's down to this percentage.
    Below(u8),
    /// Whenever on battery.
    OnBattery,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    pub appearance: Appearance,
    pub accent: Accent,
    pub wallpaper: Scene,
    pub pointer: PointerSpeed,
    /// The clock shows 24-hour time ("20:38") rather than 12 ("8:38 PM").
    pub clock_24: bool,
    /// How loud sound plays, 0 to 100.
    pub volume: u8,
    /// Genesis plays its startup chime.
    pub sounds: bool,
    /// The firewall answers pings from other computers.
    pub answer_pings: bool,
    /// Wi-Fi turns on at sign-in to join a network it knows (it's off if
    /// it was last turned off).
    pub wifi: bool,
    /// Bluetooth turns on at sign-in, so paired devices come back (it's
    /// off until it's first turned on).
    pub bluetooth: bool,
    /// Closing the lid puts the laptop to sleep (off until it's been tried
    /// on real laptops: see `sleep`).
    pub lid_sleep: bool,
    /// The discrete graphics chip (which Genesis never uses) is turned off
    /// (see `laptop`): off until it's been tried on real laptops.
    pub discrete_off: bool,
    pub saver: Saver,
}

impl Settings {
    pub const DEFAULT: Settings = Settings {
        appearance: Appearance::Dark,
        accent: Accent::Blue,
        wallpaper: Scene::Dunes,
        pointer: PointerSpeed::Normal,
        clock_24: true,
        volume: 70,
        sounds: true,
        answer_pings: false,
        wifi: true,
        bluetooth: false,
        lid_sleep: false,
        discrete_off: false,
        // As Windows has it.
        saver: Saver::Below(20),
    };

    /// Applies the "name=value" lines in `text`; anything it doesn't
    /// recognise is left alone.
    pub fn update(&mut self, text: &str) {
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else { continue };
            match (name.trim(), value.trim()) {
                ("appearance", "dark") => self.appearance = Appearance::Dark,
                ("appearance", "light") => self.appearance = Appearance::Light,
                // (The names before Graphite still work.)
                ("accent", "orange" | "aurora" | "sunset") => self.accent = Accent::Orange,
                ("accent", "blue" | "ocean") => self.accent = Accent::Blue,
                ("accent", "green" | "forest") => self.accent = Accent::Green,
                ("accent", "graphite") => self.accent = Accent::Graphite,
                ("wallpaper", "contours" | "dawn" | "ember" | "midnight" | "daylight") => self.wallpaper = Scene::Contours,
                ("wallpaper", "aurora") => self.wallpaper = Scene::Aurora,
                ("wallpaper", "dunes") => self.wallpaper = Scene::Dunes,
                ("wallpaper", "lagoon") => self.wallpaper = Scene::Lagoon,
                ("wallpaper", "dots") => self.wallpaper = Scene::Dots,
                ("wallpaper", "plain") => self.wallpaper = Scene::Plain,
                ("pointer", "slow") => self.pointer = PointerSpeed::Slow,
                ("pointer", "normal") => self.pointer = PointerSpeed::Normal,
                ("pointer", "fast") => self.pointer = PointerSpeed::Fast,
                ("clock", "24") => self.clock_24 = true,
                ("clock", "12") => self.clock_24 = false,
                ("volume", volume) => {
                    if let Ok(volume) = volume.parse::<u8>() {
                        self.volume = volume.min(100);
                    }
                }
                ("sounds", "on") => self.sounds = true,
                ("sounds", "off") => self.sounds = false,
                ("pings", "on") => self.answer_pings = true,
                ("pings", "off") => self.answer_pings = false,
                ("wifi", "on") => self.wifi = true,
                ("wifi", "off") => self.wifi = false,
                ("bluetooth", "on") => self.bluetooth = true,
                ("bluetooth", "off") => self.bluetooth = false,
                ("lid", "sleep") => self.lid_sleep = true,
                ("lid", "nothing") => self.lid_sleep = false,
                ("dgpu", "off") => self.discrete_off = true,
                ("dgpu", "on") => self.discrete_off = false,
                ("saver", "off") => self.saver = Saver::Off,
                ("saver", "battery") => self.saver = Saver::OnBattery,
                ("saver", level) => {
                    if let Ok(level) = level.parse::<u8>() {
                        self.saver = Saver::Below(level.clamp(5, 100));
                    }
                }
                _ => {}
            }
        }
    }

    pub fn to_text(&self) -> String {
        let appearance = match self.appearance {
            Appearance::Dark => "dark",
            Appearance::Light => "light",
        };
        let accent = match self.accent {
            Accent::Orange => "orange",
            Accent::Blue => "blue",
            Accent::Green => "green",
            Accent::Graphite => "graphite",
        };
        let wallpaper = match self.wallpaper {
            Scene::Aurora => "aurora",
            Scene::Dunes => "dunes",
            Scene::Lagoon => "lagoon",
            Scene::Contours => "contours",
            Scene::Dots => "dots",
            Scene::Plain => "plain",
        };
        let pointer = match self.pointer {
            PointerSpeed::Slow => "slow",
            PointerSpeed::Normal => "normal",
            PointerSpeed::Fast => "fast",
        };
        let clock = if self.clock_24 { 24 } else { 12 };
        let sounds = if self.sounds { "on" } else { "off" };
        let pings = if self.answer_pings { "on" } else { "off" };
        let wifi = if self.wifi { "on" } else { "off" };
        let bluetooth = if self.bluetooth { "on" } else { "off" };
        let lid = if self.lid_sleep { "sleep" } else { "nothing" };
        let dgpu = if self.discrete_off { "off" } else { "on" };
        let saver = match self.saver {
            Saver::Off => String::from("off"),
            Saver::OnBattery => String::from("battery"),
            Saver::Below(level) => format!("{level}"),
        };
        format!(
            "appearance={appearance}\naccent={accent}\nwallpaper={wallpaper}\npointer={pointer}\nclock={clock}\nvolume={}\nsounds={sounds}\npings={pings}\nwifi={wifi}\nbluetooth={bluetooth}\nlid={lid}\ndgpu={dgpu}\nsaver={saver}\n",
            self.volume
        )
    }
}

const FOLDER: &str = "/data/genesis";
const FILE: &str = "/data/genesis/settings.txt";

static SETTINGS: Mutex<Settings> = Mutex::new(Settings::DEFAULT);
/// The settings changed since the desktop last looked.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Reads the saved settings, if there are any.
pub fn load() {
    if let Ok(bytes) = fs::read(FILE)
        && let Ok(text) = core::str::from_utf8(&bytes)
    {
        SETTINGS.lock().update(text);
    }
}

pub fn current() -> Settings {
    *SETTINGS.lock()
}

/// Changes settings (from "name=value" lines) and saves them. The change
/// takes effect even if saving fails.
pub fn change(text: &str) -> Result<(), &'static str> {
    let settings = {
        let mut settings = SETTINGS.lock();
        settings.update(text);
        *settings
    };
    CHANGED.store(true, Relaxed);
    super::desktop::stir();
    if !fs::is_dir(FOLDER) {
        fs::make_dir(FOLDER)?;
    }
    fs::write(FILE, settings.to_text().as_bytes())
}

/// Whether the settings changed since the last call.
pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}
