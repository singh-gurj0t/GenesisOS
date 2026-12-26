//! Settings: how Genesis looks and behaves. Changes take effect at once,
//! everywhere, and are saved for next time.
//!
//! - Appearance: dark or light, the accent colour, and the wallpaper
//!   (Aurora, Dunes and Lagoon are pictures, shown as such on their tiles).
//! - Account: your name and password.
//! - Sound: the volume, and the startup chime.
//! - Pointer and clock: how fast the pointer moves, and 24- or 12-hour time.
//! - Power: whether closing a laptop's lid puts it to sleep.
//! - About this PC: the processor, memory and screen.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use genesis::gui::fonts;
use genesis::ui::theme::Palette;
use genesis::ui::{Rect, Style, TextField, Ui};
use genesis::{Color, Event, Window};

genesis::entry!(main);

const WIDTH: usize = 880;
const HEIGHT: usize = 660;
const SIDEBAR: i32 = 220;
const MARGIN: i32 = 36;

// Control ids; segmented choices take one per option.
const SECTIONS: u32 = 1;
const MODES: u32 = 10;
const ACCENTS: u32 = 20;
const WALLPAPERS: u32 = 30;
const POINTER: u32 = 40;
const CLOCK: u32 = 50;
const NAME_FIELD: u32 = 60;
const RENAME: u32 = 61;
const CURRENT_PASSWORD: u32 = 62;
const NEW_PASSWORD: u32 = 63;
const CONFIRM_PASSWORD: u32 = 64;
const CHANGE_PASSWORD: u32 = 65;
const ENCRYPT_PASSWORD: u32 = 66;
const ENCRYPT: u32 = 67;
const VOLUME: u32 = 70;
const STARTUP_SOUND: u32 = 80;
const TEST_SOUND: u32 = 81;
const LID_SLEEP: u32 = 90;
const DISCRETE_OFF: u32 = 91;
const SAVER: u32 = 92;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Account,
    Sound,
    PointerAndClock,
    Power,
    About,
}

const SECTION_NAMES: [(Section, &str); 6] = [
    (Section::Appearance, "Appearance"),
    (Section::Account, "Account"),
    (Section::Sound, "Sound"),
    (Section::PointerAndClock, "Pointer and clock"),
    (Section::Power, "Power"),
    (Section::About, "About this PC"),
];

/// The accents: setting value, name, and its colour (Graphite's swatch is
/// half its light-look ink, half its dark-look grey).
const ACCENT_CHOICES: [(&str, &str, Color); 4] = [
    ("orange", "Orange", Color(255, 140, 26)),
    ("blue", "Blue", Color(10, 122, 255)),
    ("green", "Green", Color(40, 180, 84)),
    ("graphite", "Graphite", Color(108, 108, 116)),
];

/// The wallpapers: setting value and name.
const WALLPAPER_CHOICES: [(&str, &str); 6] = [("aurora", "Aurora"), ("dunes", "Dunes"), ("lagoon", "Lagoon"), ("contours", "Contours"), ("dots", "Dots"), ("plain", "Plain")];

/// Where the wallpapers' pictures are.
const ASSETS: &str = "/boot/genesis/assets";

/// The picture a wallpaper shows (dark or light), if it's one.
fn picture_file(choice: &str, dark: bool) -> Option<&'static str> {
    Some(match (choice, dark) {
        ("aurora", true) => "wallpaper-dark.jpg",
        ("aurora", false) => "wallpaper-light.jpg",
        ("dunes", true) => "wallpaper-dunes-dark.jpg",
        ("dunes", false) => "wallpaper-dunes-light.jpg",
        ("lagoon", true) => "wallpaper-lagoon-dark.jpg",
        ("lagoon", false) => "wallpaper-lagoon-light.jpg",
        _ => return None,
    })
}



struct Settings {
    ui: Ui,
    section: Section,
    /// The settings as the kernel has them: "name=value" lines.
    current: String,
    /// What went wrong saving, if anything.
    problem: Option<String>,
    /// The account page: a new name, the passwords, and how the last change went.
    name: TextField,
    current_password: TextField,
    new_password: TextField,
    confirm_password: TextField,
    account_message: Option<(String, bool)>,
    /// Turning encryption on: the password, how it went, and whether the
    /// files already there are being encrypted (the page then updates
    /// itself).
    encrypt_password: TextField,
    encrypt_message: Option<(String, bool)>,
    encrypting: bool,
    /// Something changed after it was drawn: draw it again.
    stale: bool,
    /// The wallpapers' pictures, shrunk for their tiles (read once): by
    /// file and size; `None` if one couldn't be read.
    thumbnails: Vec<(String, Option<Vec<u32>>)>,
}

fn main() {
    let window = match Window::new("Settings", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("settings: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(760, 600);
    let mut app = Settings {
        ui: Ui::new(window),
        section: Section::Appearance,
        current: genesis::settings(),
        problem: None,
        name: TextField::new("Your name"),
        current_password: TextField::secret("Current password"),
        new_password: TextField::secret("New password"),
        confirm_password: TextField::secret("New password again"),
        account_message: None,
        encrypt_password: TextField::secret("Your password"),
        encrypt_message: None,
        encrypting: false,
        stale: false,
        thumbnails: Vec::new(),
    };
    app.name.set_text(value(&genesis::account_info(), "name"));
    app.draw();
    loop {
        // While files are being encrypted, the page shows how far along,
        // drawn again twice a second.
        let event = if app.encrypting {
            match app.ui.poll_event() {
                Some(event) => event,
                None => {
                    genesis::sleep(500);
                    app.draw();
                    continue;
                }
            }
        } else {
            app.ui.next_event()
        };
        match event {
            Event::Close => break,
            Event::SettingsChanged => app.current = genesis::settings(),
            _ => {}
        }
        app.draw();
        while core::mem::take(&mut app.stale) {
            app.draw();
        }
    }
}

/// A setting's value in "name=value" lines.
fn value<'a>(settings: &'a str, name: &str) -> &'a str {
    settings.lines().find_map(|line| line.split_once('=').filter(|(n, _)| n.trim() == name).map(|(_, v)| v.trim())).unwrap_or("")
}

impl Settings {
    fn value(&self, name: &str) -> &str {
        value(&self.current, name)
    }

    /// Changes one setting; the desktop applies it at once.
    fn set(&mut self, name: &str, choice: &str) {
        if self.value(name) == choice {
            return;
        }
        self.problem = genesis::change_settings(&format!("{name}={choice}\n")).err().map(|e| format!("Couldn't save the settings: {e}."));
        self.current = genesis::settings();
    }

    fn draw(&mut self) {
        let p = self.ui.palette();
        let (width, height) = (self.ui.width(), self.ui.height());
        self.ui.clear(p.layer);

        // The sidebar.
        // (Frosted glass, while the window is in front.)
        self.ui.window().fill_rect(0, 0, SIDEBAR, height, p.sidebar);
        self.ui.window().fill_rect(SIDEBAR - 1, 0, 1, height, p.stroke);
        self.ui.text(24, 24, "Settings", &fonts::SUBTITLE, p.text);
        let row = |i: usize| Rect::new(12, 76 + i as i32 * 44, SIDEBAR - 24, 38);
        // Clicks first, so every row is drawn knowing which section is open.
        for (i, (section, _)) in SECTION_NAMES.iter().enumerate() {
            if self.ui.button(SECTIONS + i as u32, row(i), "", Style::Quiet) {
                self.section = *section;
            }
        }
        for (i, (section, name)) in SECTION_NAMES.iter().enumerate() {
            let row = row(i);
            let window = self.ui.window();
            if self.section == *section {
                window.fill_round_rect(row.x, row.y, row.w, row.h, 8, p.selected);
                window.fill_round_rect(row.x, row.y + 10, 3, row.h - 20, 1, p.accent);
            }
            let color = if self.section == *section { p.text } else { p.text_secondary };
            window.draw_text_in(row.x + 16, fonts::UI.centered_top(row.y, row.h), name, &fonts::UI, color);
        }

        let page = Rect::new(SIDEBAR + MARGIN, MARGIN, width - SIDEBAR - 2 * MARGIN, height - 2 * MARGIN);
        match self.section {
            Section::Appearance => self.draw_appearance(page, p),
            Section::Account => self.draw_account(page, p),
            Section::Sound => self.draw_sound(page, p),
            Section::PointerAndClock => self.draw_pointer_and_clock(page, p),
            Section::Power => self.draw_power(page, p),
            Section::About => self.draw_about(page, p),
        }
        if let Some(problem) = &self.problem {
            self.ui.label(page.x, height - 30, problem, p.text_secondary);
        }
        self.ui.present();
    }

    fn heading(&mut self, x: i32, y: i32, text: &str, p: Palette) {
        self.ui.text(x, y, text, &fonts::BODY_STRONG, p.text);
    }

    fn draw_appearance(&mut self, page: Rect, p: Palette) {
        self.ui.text(page.x, page.y, "Appearance", &fonts::TITLE, p.text);

        // Dark or light: a little window in each.
        let mut y = page.y + 64;
        self.heading(page.x, y, "Mode", p);
        y += 30;
        let light = self.value("appearance") == "light";
        for (i, (choice, name, back, bar, card)) in [
            ("dark", "Dark", Color(28, 28, 32), Color(38, 38, 44), Color(60, 60, 68)),
            ("light", "Light", Color(246, 246, 248), Color(236, 236, 241), Color(218, 218, 226)),
        ]
        .into_iter()
        .enumerate()
        {
            let tile = Rect::new(page.x + i as i32 * 196, y, 184, 112);
            if self.ui.tile(MODES + i as u32, tile, light == (i == 1)) {
                self.set("appearance", choice);
            }
            let window = self.ui.window();
            window.fill_round_rect(tile.x + 14, tile.y + 12, tile.w - 28, 60, 6, back);
            window.fill_round_rect(tile.x + 14, tile.y + 12, tile.w - 28, 14, 6, bar);
            window.fill_rect(tile.x + 22, tile.y + 12, tile.w - 44, 2, p.accent);
            window.fill_round_rect(tile.x + 24, tile.y + 34, 70, 8, 3, card);
            window.fill_round_rect(tile.x + 24, tile.y + 48, 110, 8, 3, card);
            self.ui.label(tile.x + 16, tile.y + 82, name, p.text);
        }

        // The accent.
        y += 140;
        self.heading(page.x, y, "Accent colour", p);
        y += 30;
        // The names before Graphite count as their nearest new colour.
        let current = match self.value("accent") {
            "aurora" | "sunset" => String::from("orange"),
            "" => String::from("blue"),
            "ocean" => String::from("blue"),
            "forest" => String::from("green"),
            other => String::from(other),
        };
        for (i, (choice, name, color)) in ACCENT_CHOICES.into_iter().enumerate() {
            let tile = Rect::new(page.x + i as i32 * 128, y, 116, 84);
            if self.ui.tile(ACCENTS + i as u32, tile, current == choice) {
                self.set("accent", choice);
            }
            let window = self.ui.window();
            let (cx, cy) = (tile.x + 28, tile.y + 28);
            window.fill_circle(cx, cy, 13, p.stroke_strong);
            if choice == "graphite" {
                window.fill_circle(cx, cy, 12, Color(52, 50, 46));
                window.set_clip(cx, cy - 12, 13, 25);
                window.fill_circle(cx, cy, 12, color);
                window.reset_clip();
            } else {
                window.fill_circle(cx, cy, 12, color);
            }
            self.ui.label(tile.x + 14, tile.y + 52, name, p.text);
        }

        // The wallpaper.
        y += 112;
        self.heading(page.x, y, "Wallpaper", p);
        y += 30;
        let current = match self.value("wallpaper") {
            "contours" | "dawn" | "ember" | "midnight" | "daylight" => "contours",
            "dunes" => "dunes",
            "aurora" => "aurora",
            "lagoon" => "lagoon",
            "dots" => "dots",
            "plain" => "plain",
            _ => "dunes",
        };
        let dark = p.text.0 > 128;
        // As many tiles to a row as fit.
        let per_row = ((page.w + 12) / 136).max(1);
        for (i, (choice, name)) in WALLPAPER_CHOICES.into_iter().enumerate() {
            let (column, row) = (i as i32 % per_row, i as i32 / per_row);
            let tile = Rect::new(page.x + column * 136, y + row * 120, 124, 108);
            if self.ui.tile(WALLPAPERS + i as u32, tile, current == choice) {
                self.set("wallpaper", choice);
            }
            let area = Rect::new(tile.x + 8, tile.y + 8, tile.w - 16, 64);
            match self.thumbnail(choice, dark, area.w as usize, area.h as usize) {
                Some(pixels) => self.ui.window().draw_pixels(area.x, area.y, area.w as usize, area.h as usize, &pixels),
                None => draw_wallpaper_preview(self.ui.window(), area, choice, &p),
            }
            self.ui.label(tile.x + 12, tile.y + 80, name, p.text);
        }
    }

    /// A wallpaper's picture (dark or light), shrunk to `width` by
    /// `height` for its tile: read and shrunk once. `None` for wallpapers
    /// that aren't pictures, or whose picture isn't there.
    fn thumbnail(&mut self, choice: &str, dark: bool, width: usize, height: usize) -> Option<Vec<u32>> {
        let file = picture_file(choice, dark)?;
        let key = format!("{file} {width}x{height}");
        if !self.thumbnails.iter().any(|(k, _)| *k == key) {
            let picture = genesis::read_file(&format!("{ASSETS}/{file}"))
                .ok()
                .and_then(|bytes| genesis_image::decode_with(&bytes, &genesis::thread::parallel).ok())
                .map(|image| image.resized(width, height).over(0));
            self.thumbnails.push((key.clone(), picture));
        }
        self.thumbnails.iter().find(|(k, _)| *k == key).and_then(|(_, picture)| picture.clone())
    }

    fn draw_account(&mut self, page: Rect, p: Palette) {
        self.ui.text(page.x, page.y, "Account", &fonts::TITLE, p.text);
        let info = genesis::account_info();
        if info.is_empty() {
            self.ui.label(page.x, page.y + 64, "There's no account: Genesis keeps it on the data disk, and there isn't one.", p.text_secondary);
            return;
        }
        let (name, has_password) = (String::from(value(&info, "name")), value(&info, "password") == "yes");

        // Who: an initial in a disc, the name, and whether there's a password.
        let (cx, cy) = (page.x + 30, page.y + 92);
        self.ui.window().fill_circle(cx, cy, 30, p.accent);
        let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        let face = &fonts::TITLE;
        self.ui.text(cx - face.width(&initial) as i32 / 2, face.centered_top(cy - 30, 60), &initial, face, p.on_accent);
        self.ui.text(page.x + 78, page.y + 66, &name, &fonts::SUBTITLE, p.text);
        let status = if has_password { "Signs in with a password" } else { "Signs in without a password" };
        self.ui.label(page.x + 78, page.y + 96, status, p.text_secondary);

        // The name.
        let mut y = page.y + 150;
        self.heading(page.x, y, "Name", p);
        y += 30;
        let field = self.ui.text_field(NAME_FIELD, Rect::new(page.x, y, 300, 38), &mut self.name);
        if self.ui.button(RENAME, Rect::new(page.x + 312, y, 110, 38), "Rename", Style::Normal) || field.submitted {
            self.stale = true;
            self.account_message = Some(match genesis::rename_account(self.name.text()) {
                Ok(()) => (String::from("Your name is changed."), false),
                Err(e) => (format!("Couldn't change your name: {e}."), true),
            });
        }

        // The password.
        y += 72;
        self.heading(page.x, y, "Password", p);
        self.ui.label(page.x, y + 24, "Leave the new password empty to sign in without one.", p.text_secondary);
        y += 56;
        let mut submitted = false;
        if has_password {
            submitted |= self.ui.text_field(CURRENT_PASSWORD, Rect::new(page.x, y, 300, 38), &mut self.current_password).submitted;
            y += 50;
        }
        submitted |= self.ui.text_field(NEW_PASSWORD, Rect::new(page.x, y, 240, 38), &mut self.new_password).submitted;
        submitted |= self.ui.text_field(CONFIRM_PASSWORD, Rect::new(page.x + 252, y, 240, 38), &mut self.confirm_password).submitted;
        y += 54;
        if self.ui.button(CHANGE_PASSWORD, Rect::new(page.x, y, 170, 38), "Change password", Style::Primary) || submitted {
            self.stale = true;
            self.account_message = Some(if self.new_password.text() != self.confirm_password.text() {
                (String::from("The new passwords don't match."), true)
            } else {
                match genesis::change_password(self.current_password.text(), self.new_password.text()) {
                    Ok(()) => {
                        for field in [&mut self.current_password, &mut self.new_password, &mut self.confirm_password] {
                            field.set_text("");
                        }
                        (String::from("Your password is changed."), false)
                    }
                    Err(e) => (format!("Couldn't change your password: {e}."), true),
                }
            });
        }
        if let Some((message, bad)) = &self.account_message {
            let color = if *bad { Color(229, 72, 77) } else { p.text_secondary };
            self.ui.label(page.x + 186, fonts::UI.centered_top(y, 38), message, color);
        }

        // Encrypting the files.
        y += 64;
        self.heading(page.x, y, "Encryption", p);
        y += 26;
        let state = genesis::files_encryption();
        self.encrypting = value(&state, "state") == "working";
        match value(&state, "state") {
            "on" => {
                self.ui.label(page.x, y, "Your files are encrypted: only your password opens them, even if the drive is taken.", p.text_secondary);
                self.ui.label(page.x, y + 22, "Their names and sizes stay visible.", p.text_tertiary);
            }
            "working" => {
                let line = format!("Encrypting your files: {} of {}...", value(&state, "done"), value(&state, "total"));
                self.ui.label(page.x, y, &line, p.text_secondary);
            }
            _ if !has_password => {
                self.ui.label(page.x, y, "Set a password above first: it's what will open your files.", p.text_secondary);
            }
            _ => {
                self.ui.label(page.x, y, "Only your password will open your files. If you forget it, nothing can.", p.text_secondary);
                y += 28;
                let field = self.ui.text_field(ENCRYPT_PASSWORD, Rect::new(page.x, y, 240, 38), &mut self.encrypt_password);
                if self.ui.button(ENCRYPT, Rect::new(page.x + 252, y, 170, 38), "Encrypt my files", Style::Primary) || field.submitted {
                    self.stale = true;
                    self.encrypt_message = Some(match genesis::encrypt_files(self.encrypt_password.text()) {
                        Ok(()) => (String::from("Encrypting your files..."), false),
                        Err(e) => (format!("Couldn't: {e}."), true),
                    });
                    self.encrypt_password.set_text("");
                }
                if let Some((message, bad)) = &self.encrypt_message {
                    let color = if *bad { Color(229, 72, 77) } else { p.text_secondary };
                    self.ui.label(page.x + 434, fonts::UI.centered_top(y, 38), message, color);
                }
            }
        }
    }

    fn draw_sound(&mut self, page: Rect, p: Palette) {
        self.ui.text(page.x, page.y, "Sound", &fonts::TITLE, p.text);
        let info = genesis::system_info();
        let card = value(&info, "sound");
        let mut y = page.y + 64;
        if card.is_empty() || card == "none" {
            self.ui.label(page.x, y, "No sound card found. Genesis knows Intel HD Audio, which nearly every PC has.", p.text_secondary);
            return;
        }
        self.ui.label(page.x, y, card, p.text_secondary);

        y += 48;
        self.heading(page.x, y, "Volume", p);
        y += 30;
        let levels = [0u8, 25, 50, 75, 100];
        let volume: u8 = self.value("volume").parse().unwrap_or(70);
        let nearest = levels.iter().enumerate().min_by_key(|&(_, level)| (*level as i32 - volume as i32).abs()).map_or(3, |(i, _)| i);
        if let Some(choice) = self.ui.segmented(VOLUME, Rect::new(page.x, y, 400, 40), &["Off", "25%", "50%", "75%", "100%"], nearest) {
            self.set("volume", &format!("{}", levels[choice]));
            genesis::audio::chime();
        }

        y += 72;
        let mut startup = self.value("sounds") != "off";
        if self.ui.checkbox(STARTUP_SOUND, Rect::new(page.x, y, 400, 28), "Play a chime when Genesis starts", &mut startup) {
            self.set("sounds", if startup { "on" } else { "off" });
        }
        y += 52;
        if self.ui.button(TEST_SOUND, Rect::new(page.x, y, 170, 38), "Play a test sound", Style::Normal) {
            genesis::audio::chime();
        }
    }

    fn draw_pointer_and_clock(&mut self, page: Rect, p: Palette) {
        self.ui.text(page.x, page.y, "Pointer and clock", &fonts::TITLE, p.text);
        let mut y = page.y + 64;

        self.heading(page.x, y, "Pointer speed", p);
        self.ui.label(page.x, y + 24, "How far the pointer moves when you move the mouse.", p.text_secondary);
        y += 56;
        let speeds = ["slow", "normal", "fast"];
        let speed = speeds.iter().position(|&s| s == self.value("pointer")).unwrap_or(1);
        if let Some(choice) = self.ui.segmented(POINTER, Rect::new(page.x, y, 360, 40), &["Slow", "Normal", "Fast"], speed) {
            self.set("pointer", speeds[choice]);
        }

        y += 84;
        self.heading(page.x, y, "Clock", p);
        self.ui.label(page.x, y + 24, "How the island and the menu bar show the time.", p.text_secondary);
        y += 56;
        let twelve = (self.value("clock") == "12") as usize;
        if let Some(choice) = self.ui.segmented(CLOCK, Rect::new(page.x, y, 360, 40), &["24-hour (20:30)", "12-hour (8:30 PM)"], twelve) {
            self.set("clock", if choice == 1 { "12" } else { "24" });
        }
    }

    fn draw_power(&mut self, page: Rect, p: Palette) {
        self.ui.text(page.x, page.y, "Power", &fonts::TITLE, p.text);
        let info = genesis::system_info();
        let mut y = page.y + 64;
        if value(&info, "battery") == "yes" {
            self.heading(page.x, y, "Battery saver", p);
            self.ui.label(page.x, y + 24, "On battery: dims the screen sooner and turns it off when idle, slows the processor, and skips animations.", p.text_secondary);
            y += 56;
            let choices = ["off", "20", "50", "battery"];
            let chosen = choices.iter().position(|&c| c == self.value("saver")).unwrap_or(1);
            if let Some(choice) = self.ui.segmented(SAVER, Rect::new(page.x, y, 460, 40), &["Off", "Below 20%", "Below 50%", "Always"], chosen) {
                self.set("saver", choices[choice]);
            }
            y += 72;
        }
        self.heading(page.x, y, "Sleep", p);
        let how = format!("This PC sleeps by {}.", value(&info, "sleep"));
        self.ui.label(page.x, y + 24, &how, p.text_secondary);
        y += 64;
        if value(&info, "lid") == "yes" {
            let mut sleeps = self.value("lid") == "sleep";
            if self.ui.checkbox(LID_SLEEP, Rect::new(page.x, y, 460, 28), "Sleep when the lid closes", &mut sleeps) {
                self.set("lid", if sleeps { "sleep" } else { "nothing" });
            }
            y += 40;
            self.ui.label(page.x, y, "New, and not yet tried on a real laptop. Opening the lid wakes it, to the lock screen.", p.text_tertiary);
            self.ui.label(page.x, y + 22, "The terminal's 'standby 10' tries it for ten seconds; 'battery' says how it went.", p.text_tertiary);
            y += 64;
        } else {
            self.ui.label(page.x, y, "It has no lid the firmware tells Genesis about.", p.text_secondary);
            y += 40;
        }
        if value(&info, "dgpu") != "yes" {
            return;
        }
        y += 8;
        self.heading(page.x, y, "Graphics", p);
        self.ui.label(page.x, y + 24, "This PC has a second graphics chip (NVIDIA's, on HP's Victus) that Genesis doesn't use.", p.text_secondary);
        y += 64;
        let mut off = self.value("dgpu") == "off";
        if self.ui.checkbox(DISCRETE_OFF, Rect::new(page.x, y, 460, 28), "Turn the second graphics chip off", &mut off) {
            self.set("dgpu", if off { "off" } else { "on" });
        }
        y += 40;
        self.ui.label(page.x, y, "Saves battery (Windows shows it using about 12 W). A screen on its HDMI port then stays dark,", p.text_tertiary);
        self.ui.label(page.x, y + 22, "as it does in Genesis anyway. New, and not yet tried: 'power gpu off' tries it once.", p.text_tertiary);
    }

    fn draw_about(&mut self, page: Rect, p: Palette) {
        let info = genesis::system_info();
        let window = self.ui.window();
        // The Genesis mark: a disc with its lower part cut off by a horizon.
        let (cx, cy) = (page.x + 32, page.y + 32);
        window.fill_circle(cx, cy, 30, p.accent);
        window.set_clip(cx - 32, cy + 6, 64, 28);
        window.fill_circle(cx, cy, 31, p.accent.mix(p.layer, 150));
        window.set_clip(cx - 32, cy + 4, 64, 3);
        window.fill_circle(cx, cy, 31, p.layer);
        window.reset_clip();
        self.ui.text(page.x + 84, page.y + 6, "Genesis OS", &fonts::TITLE, p.text);
        let version = format!("Version {}", value(&info, "version"));
        self.ui.label(page.x + 86, page.y + 44, &version, p.text_secondary);

        let card = Rect::new(page.x, page.y + 100, page.w, 248);
        self.ui.card(card);
        let uptime: u64 = value(&info, "uptime").parse().unwrap_or(0);
        let screen = value(&info, "screen").replace('x', " × ");
        let facts = [
            ("Processor", format!("{} cores", value(&info, "cores"))),
            ("Memory", format!("{} MiB, {} MiB in use", value(&info, "memory"), value(&info, "memory_used"))),
            ("Screen", format!("{screen} pixels")),
            ("Running for", format!("{}h {}m {}s", uptime / 3600, uptime / 60 % 60, uptime % 60)),
            ("Network", String::from(value(&info, "network"))),
            ("Sound", String::from(value(&info, "sound"))),
        ];
        for (i, (name, fact)) in facts.iter().enumerate() {
            let y = card.y + 22 + i as i32 * 36;
            self.ui.text(card.x + 20, y, name, &fonts::BODY, p.text_secondary);
            self.ui.text(card.x + 180, y, fact, &fonts::BODY, p.text);
        }
        self.ui.label(page.x, card.bottom() + 20, "The screen size is set when Genesis starts: run.ps1 -Resolution 1280x800, say.", p.text_tertiary);
    }
}


/// A small picture of a wallpaper, in the colours the desktop would use.
fn draw_wallpaper_preview(window: &mut Window, area: Rect, choice: &str, p: &Palette) {
    let dark = p.text.0 > 128;
    let base = p.layer.mix(Color(0, 0, 0), if dark { 40 } else { 14 });
    let (line, index) = (base.mix(p.text, 22), base.mix(p.text, 40));
    window.fill_round_rect(area.x, area.y, area.w, area.h, 4, base);
    window.set_clip(area.x, area.y, area.w, area.h);
    match choice {
        "aurora" => {
            // Soft glows of colour, as on the desktop: worked out pixel by
            // pixel, it's small.
            let (back_top, back_bottom) = if dark { (Color(18, 20, 44), Color(5, 5, 14)) } else { (Color(234, 237, 251), Color(212, 218, 240)) };
            let glows = [(14, 88, 56, p.accent), (79, 23, 61, Color(124, 72, 240)), (100, 94, 48, Color(14, 160, 226)), (40, 8, 40, Color(236, 62, 148))];
            for py in 0..area.h {
                let color = back_top.mix(back_bottom, (py * 255 / area.h.max(1)) as u8);
                for px in 0..area.w {
                    let mut c = color;
                    for &(gx, gy, radius, glow) in &glows {
                        let (dx, dy, r) = (px * 100 / area.w.max(1) - gx, py * 100 / area.h.max(1) - gy, radius);
                        let d2 = dx * dx + dy * dy * area.h * area.h / (area.w * area.w).max(1) * 4;
                        if d2 < r * r {
                            let f = (r * r - d2) * 255 / (r * r);
                            c = c.mix(if dark { glow } else { glow.mix(Color(255, 255, 255), 110) }, (f * f / 255 * 3 / 4) as u8);
                        }
                    }
                    window.put_pixel(area.x + px, area.y + py, c);
                }
            }
        }
        "contours" => {
            // Rings around two hills, every fifth one stronger.
            for (cx, cy, rings) in [(area.x + area.w / 3, area.y + area.h / 2 + 6, 9), (area.right() - 10, area.y + 8, 5)] {
                for ring in (1..=rings).rev() {
                    let r = ring * 7;
                    let color = if ring % 5 == 0 { index } else { line };
                    window.fill_circle(cx, cy, r, color);
                    window.fill_circle(cx, cy, r - 1, base);
                }
            }
        }
        "dots" => {
            for y in (area.y + 4..area.bottom()).step_by(8) {
                for x in (area.x + 4..area.right()).step_by(8) {
                    window.put_pixel(x, y, index);
                }
            }
        }
        _ => {}
    }
    window.reset_clip();
}
