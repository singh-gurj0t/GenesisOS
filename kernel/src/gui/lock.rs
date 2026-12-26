//! The lock screen. The first time Genesis starts, it asks for a name and
//! (optionally) a password to make the account; after that, it starts
//! locked, showing the time over the wallpaper and asking for the
//! password. Windows key + L locks it again.
//!
//! While it's up, nothing else is drawn and all typing comes here.
//!
//! Started from a USB stick, the drive with the account comes up a few
//! seconds after the desktop does; until then the lock screen waits for it,
//! rather than deciding there's no account and starting unlocked.
//!
//! Checking a password takes a moment on purpose (see `accounts`), so it's
//! done on a thread of its own while the lock screen shows it's working;
//! the desktop then fades in (see `Desktop::unlocked`).

use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::surface::{BODY, CAPTION, DISPLAY, SUBTITLE, Surface, TITLE, UI, shape};
use super::theme::{RADIUS, palette};
use crate::{accounts, fs, interrupts, keyboard, scheduler};

type Rect = (i32, i32, i32, i32);

fn inside((x, y, w, h): Rect, px: i32, py: i32) -> bool {
    (x..x + w).contains(&px) && (y..y + h).contains(&py)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Making the account: name, password, the password again.
    Setup,
    /// Signing in.
    SignIn,
    /// The drive the account is on isn't there yet: waiting for it, until
    /// this many ticks.
    Waiting { until: u64 },
}

/// How long to wait for the drive the account is on.
const WAIT_FOR_DRIVE_SECONDS: u64 = 30;

/// A password on its way to the thread checking it, and what it found, on
/// its way back.
static TO_CHECK: Mutex<Option<String>> = Mutex::new(None);
static CHECKED: Mutex<Option<accounts::Check>> = Mutex::new(None);

pub struct Lock {
    mode: Mode,
    name: String,
    has_password: bool,
    fields: Vec<String>,
    focus: usize,
    /// What went wrong, shown under the fields.
    message: Option<&'static str>,
    /// Signing in: since when (in ticks) the password's been checked.
    checking: Option<u64>,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Nothing typed here stays in memory.
        self.fields.iter_mut().for_each(wipe);
    }
}

/// Zeroes a string (a password) before it's let go.
fn wipe(text: &mut String) {
    // SAFETY: zero bytes are still UTF-8; the writes are volatile so they
    // aren't left out as "never read".
    for byte in unsafe { text.as_bytes_mut() } {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    text.clear();
}

/// The thread that checks a password: it takes most of a second without
/// the processor's SHA instructions, and the desktop goes on meanwhile.
fn check_password(_: usize) {
    let Some(mut password) = TO_CHECK.lock().take() else { return };
    let found = accounts::check(&password);
    wipe(&mut password);
    *CHECKED.lock() = Some(found);
}

/// Where everything goes on a screen `width` by `height`.
struct Layout {
    fields: Vec<Rect>,
    button: Rect,
}

impl Lock {
    /// How Genesis starts: making the account, or locked. `None` when
    /// there's no data disk to keep an account on.
    pub fn at_start() -> Option<Lock> {
        if !accounts::possible() {
            // The boot drive itself not being there yet means it's a USB
            // stick still starting up, with the data drive on it: wait.
            if fs::mounts().iter().any(|m| m.name == "boot") {
                return None;
            }
            let until = interrupts::ticks() + WAIT_FOR_DRIVE_SECONDS * interrupts::TIMER_HZ;
            return Some(Lock { mode: Mode::Waiting { until }, name: String::new(), has_password: false, fields: Vec::new(), focus: 0, message: None, checking: None });
        }
        match accounts::load() {
            Some(_) => Lock::now(),
            None => Some(Lock { mode: Mode::Setup, name: String::new(), has_password: false, fields: alloc::vec![String::new(); 3], focus: 0, message: None, checking: None }),
        }
    }

    /// While waiting: what it should be now. `Some` with the lock screen
    /// for the account once the drive is there (or `None` inside, if no
    /// drive came in time, or it holds no account and can't); `None` while
    /// still waiting.
    pub fn recheck(&self) -> Option<Option<Lock>> {
        let Mode::Waiting { until } = self.mode else { return None };
        if accounts::possible() || fs::mounts().iter().any(|m| m.name == "boot") {
            return Some(Lock::at_start());
        }
        (interrupts::ticks() > until).then_some(None)
    }

    /// Locks now, if there's an account to sign in to.
    pub fn now() -> Option<Lock> {
        let account = accounts::load()?;
        let fields = if account.has_password { alloc::vec![String::new()] } else { Vec::new() };
        Some(Lock { mode: Mode::SignIn, name: account.name, has_password: account.has_password, fields, focus: 0, message: None, checking: None })
    }

    /// Whether a password is being checked.
    pub fn checking(&self) -> bool {
        self.checking.is_some()
    }

    /// While checking: whether it's done. `Some(true)` signs in;
    /// `Some(false)` means it wasn't right (the lock screen says so).
    pub fn poll(&mut self) -> Option<bool> {
        self.checking?;
        let found = CHECKED.lock().take()?;
        self.checking = None;
        self.message = Some(match found {
            accounts::Check::Right => return Some(true),
            accounts::Check::Wrong => "That password isn't right. Try again.",
            accounts::Check::Wait => "Too many wrong tries. Wait a moment, then try again.",
        });
        if let Some(field) = self.fields.first_mut() {
            wipe(field);
        }
        Some(false)
    }

    /// What changes while checking: the field, the button and the line
    /// under them.
    pub fn busy_area(&self, width: i32, height: i32) -> Rect {
        let layout = self.layout(width, height);
        let (_, y, _, h) = layout.fields.first().copied().unwrap_or(layout.button);
        (width / 2 - 220, y - 4, 440, h + 48)
    }

    fn layout(&self, width: i32, height: i32) -> Layout {
        let cx = width / 2;
        match self.mode {
            Mode::Setup => {
                let (w, top) = (376, height / 2 - 150);
                let fields = (0..3).map(|i| (cx - w / 2, top + 26 + i * 72, w, 40)).collect();
                Layout { fields, button: (cx - w / 2, top + 26 + 3 * 72 + 4, w, 42) }
            }
            Mode::SignIn => {
                let y = height * 46 / 100 + 44 + 18 + 44;
                if self.has_password {
                    let field = (cx - 160, y, 320, 42);
                    Layout { fields: alloc::vec![field], button: (field.0 + field.2 - 38, y + 4, 34, 34) }
                } else {
                    Layout { fields: Vec::new(), button: (cx - 80, y, 160, 42) }
                }
            }
            Mode::Waiting { .. } => Layout { fields: Vec::new(), button: (0, 0, 0, 0) },
        }
    }

    /// A key while locked. Returns true once it's unlocked.
    pub fn key(&mut self, key: u8) -> bool {
        if self.checking() {
            return false;
        }
        match key {
            b'\t' | keyboard::DOWN | keyboard::UP if !self.fields.is_empty() => {
                let back = key == keyboard::UP || keyboard::key_modifiers() & keyboard::MOD_SHIFT != 0;
                let count = self.fields.len();
                self.focus = if back { (self.focus + count - 1) % count } else { (self.focus + 1) % count };
            }
            b'\n' => {
                // Enter moves on through the fields, and submits from the last.
                if self.focus + 1 < self.fields.len() {
                    self.focus += 1;
                } else {
                    return self.submit();
                }
            }
            keyboard::BACKSPACE => {
                if let Some(field) = self.fields.get_mut(self.focus) {
                    field.pop();
                }
            }
            keyboard::ESCAPE => {
                if let Some(field) = self.fields.get_mut(self.focus) {
                    field.clear();
                }
            }
            b' '..=b'~' => {
                let limit = if self.mode == Mode::Setup && self.focus == 0 { accounts::MAX_NAME } else { accounts::MAX_PASSWORD };
                if let Some(field) = self.fields.get_mut(self.focus)
                    && field.len() < limit
                {
                    field.push(key as char);
                    self.message = None;
                }
            }
            _ => {}
        }
        false
    }

    /// A click while locked. Returns true once it's unlocked.
    pub fn click(&mut self, x: i32, y: i32, width: i32, height: i32) -> bool {
        if self.checking() {
            return false;
        }
        let layout = self.layout(width, height);
        if inside(layout.button, x, y) {
            return self.submit();
        }
        if let Some(index) = layout.fields.iter().position(|&field| inside(field, x, y)) {
            self.focus = index;
        }
        false
    }

    fn submit(&mut self) -> bool {
        match self.mode {
            Mode::Waiting { .. } => false,
            Mode::Setup => {
                if self.fields[0].trim().is_empty() {
                    self.message = Some("Type your name to start.");
                    self.focus = 0;
                    return false;
                }
                if self.fields[1] != self.fields[2] {
                    self.message = Some("The two passwords don't match.");
                    self.fields[2].clear();
                    self.focus = 2;
                    return false;
                }
                match accounts::create(&self.fields[0], &self.fields[1]) {
                    Ok(()) => true,
                    Err(problem) => {
                        self.message = Some(problem);
                        false
                    }
                }
            }
            Mode::SignIn => {
                // Checked on a thread of its own (see `poll`), or here if
                // there's no room for one.
                *CHECKED.lock() = None;
                *TO_CHECK.lock() = Some(self.fields.first().cloned().unwrap_or_default());
                self.message = None;
                self.checking = Some(interrupts::ticks());
                match scheduler::spawn("sign-in", check_password, 0) {
                    Some(id) => scheduler::detach(id),
                    None => check_password(0),
                }
                self.poll() == Some(true)
            }
        }
    }

    pub fn draw(&self, frame: &mut Surface, wallpaper: &Surface, clock: &str, date: &str, cursor: (i32, i32)) {
        let p = palette();
        let (width, height) = (frame.width as i32, frame.height as i32);
        let cx = width / 2;
        frame.blit(wallpaper, 0, 0);
        let layout = self.layout(width, height);

        // The time, big, over the wallpaper.
        if matches!(self.mode, Mode::SignIn | Mode::Waiting { .. }) {
            let clock_y = height * 17 / 100;
            frame.draw_text(cx - DISPLAY.width(clock) as i32 / 2, clock_y, clock, DISPLAY, p.text, None);
            frame.draw_text(cx - BODY.width(date) as i32 / 2, clock_y + 76, date, BODY, p.text_secondary, None);
        }

        match self.mode {
            Mode::Waiting { .. } => {
                let y = height * 50 / 100;
                let note = "Looking for your Genesis drive...";
                frame.draw_text(cx - SUBTITLE.width(note) as i32 / 2, y, note, SUBTITLE, p.text, None);
                let hint = "Your account is on it; it takes a few seconds to start.";
                frame.draw_text(cx - CAPTION.width(hint) as i32 / 2, y + 40, hint, CAPTION, p.text_tertiary, None);
            }
            Mode::Setup => {
                let (fx, top) = (layout.fields[0].0, layout.fields[0].1 - 26);
                let card = (fx - 32, top - 112, layout.fields[0].2 + 64, layout.button.1 + layout.button.3 + 64 - (top - 112));
                // A pane of frosted glass.
                let covered = (card.0, card.1, card.2, card.3 - 2 * RADIUS);
                frame.drop_shadow((card.0, card.1 + 14, card.2, card.3), 2 * RADIUS, 36, if p.dark { 130 } else { 70 }, covered);
                frame.frost(card, 2 * RADIUS, p.glass, p.glass_amount);
                frame.round_outline(card.0, card.1, card.2, card.3, 2 * RADIUS, p.rim, p.rim_amount);
                frame.draw_text(fx, top - 84, "Welcome to Genesis", TITLE, p.text, None);
                frame.draw_text(fx, top - 42, "Make your account. The password is optional.", BODY, p.text_secondary, None);
                let labels = ["Your name", "Password", "Type the password again"];
                for (i, (&field, label)) in layout.fields.iter().zip(labels).enumerate() {
                    frame.draw_text(field.0, field.1 - 22, label, CAPTION, p.text_secondary, None);
                    self.draw_field(frame, field, i, i > 0);
                }
                let hovered = inside(layout.button, cursor.0, cursor.1);
                draw_button(frame, layout.button, "Get started", hovered);
                let hint = self.message.unwrap_or("Tab moves between the fields; Enter goes on.");
                let color = if self.message.is_some() { p.close_red } else { p.text_tertiary };
                frame.draw_text(fx, layout.button.1 + layout.button.3 + 18, hint, CAPTION, color, None);
            }
            Mode::SignIn => {
                // The account: its initial in a disc, and its name.
                let avatar_y = height * 46 / 100;
                frame.fill_circle(cx * shape::PX, avatar_y * shape::PX, 44 * shape::PX, p.accent);
                let initial: String = self.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                frame.draw_text(cx - TITLE.width(&initial) as i32 / 2, TITLE.centered_top(avatar_y - 44, 88), &initial, TITLE, on_accent(), None);
                let name_y = avatar_y + 44 + 18;
                frame.draw_text(cx - SUBTITLE.width(&self.name) as i32 / 2, name_y, &self.name, SUBTITLE, p.text, None);
                let hovered = inside(layout.button, cursor.0, cursor.1) && !self.checking();
                let below = if self.has_password {
                    let field = layout.fields[0];
                    self.draw_field(frame, field, 0, true);
                    let (bx, by, bw, bh) = layout.button;
                    let fill = if hovered { p.accent.mix(p.text, 40) } else { p.accent };
                    frame.fill_round_rect(bx, by, bw, bh, bh / 2, fill);
                    match self.checking {
                        Some(since) => draw_busy(frame, (bx + bw / 2, by + bh / 2), since),
                        None => {
                            frame.draw_text(bx + (bw - UI.width("→") as i32) / 2, UI.centered_top(by, bh), "→", UI, on_accent(), None);
                        }
                    }
                    field.1 + field.3
                } else {
                    let (bx, by, bw, bh) = layout.button;
                    match self.checking {
                        Some(since) => {
                            frame.fill_round_rect(bx, by, bw, bh, bh / 2, p.accent);
                            draw_busy(frame, (bx + bw / 2, by + bh / 2), since);
                        }
                        None => draw_button(frame, layout.button, "Sign in", hovered),
                    }
                    by + bh
                };
                let hint = match self.message {
                    Some(message) => message,
                    None if self.checking() => "Signing in…",
                    None if self.has_password => "Type your password and press Enter",
                    None => "Press Enter to sign in",
                };
                let color = if self.message.is_some() { p.close_red } else { p.text_tertiary };
                frame.draw_text(cx - CAPTION.width(hint) as i32 / 2, below + 16, hint, CAPTION, color, None);
            }
        }

        // Bottom left, quietly: whose computer this is.
        super::icons::draw(frame, super::icons::Icon::Logo, 28, height - 52, 24);
        frame.draw_text(62, UI.centered_top(height - 52, 24), crate::OS_NAME, UI, p.text_secondary, None);
    }

    /// A text field; passwords show as dots.
    fn draw_field(&self, frame: &mut Surface, (x, y, w, h): Rect, index: usize, secret: bool) {
        let p = palette();
        let focused = self.focus == index && !self.checking();
        // A translucent pill over the wallpaper.
        let (fill, amount) = if p.dark { (super::surface::BLACK, 96) } else { (super::surface::WHITE, 150) };
        frame.round_rect(x, y, w, h, h / 2, fill, amount, super::surface::corners::ALL);
        let (edge, edge_amount) = if focused { (p.accent, 255) } else { (p.rim, p.rim_amount) };
        frame.round_outline(x, y, w, h, h / 2, edge, edge_amount);
        let text = &self.fields[index];
        let shown: String = if secret { text.chars().map(|_| '•').collect() } else { text.clone() };
        let room = (w - 60).max(10) as usize;
        // Long text scrolls: show its end.
        let mut start = 0;
        while BODY.width(&shown[start..]) > room {
            start += shown[start..].chars().next().map_or(1, char::len_utf8);
        }
        let end = frame.draw_text(x + 18, BODY.centered_top(y, h), &shown[start..], BODY, p.text, None);
        if focused {
            frame.fill_rect(end + 1, y + 10, 2, h - 20, p.accent);
        }
    }
}

/// Three dots taking turns to brighten, centred on `(cx, cy)`: working on
/// it, since `since` (in ticks).
fn draw_busy(frame: &mut Surface, (cx, cy): (i32, i32), since: u64) {
    let p = palette();
    let ms = (interrupts::ticks().saturating_sub(since) * 1000 / interrupts::TIMER_HZ) as i32;
    for i in 0..3 {
        // Each brightens and dims over 720 ms, a third of that after the one
        // before it.
        let phase = (ms - i * 240).rem_euclid(720);
        let level = if phase < 360 { phase } else { 720 - phase };
        let color = p.accent.mix(on_accent(), (90 + level * 165 / 360) as u8);
        frame.fill_circle((cx + (i - 1) * 8) * shape::PX, cy * shape::PX, 5 * shape::PX / 2, color);
    }
}

fn on_accent() -> super::surface::Color {
    let a = palette().accent;
    let bright = a.0 as u32 * 299 + a.1 as u32 * 587 + a.2 as u32 * 114 > 110_000;
    if bright { super::surface::Color(26, 25, 23) } else { super::surface::WHITE }
}

fn draw_button(frame: &mut Surface, (x, y, w, h): Rect, label: &str, hovered: bool) {
    let p = palette();
    let fill = if hovered { p.accent.mix(p.text, 40) } else { p.accent };
    frame.fill_round_rect(x, y, w, h, h / 2, fill);
    frame.draw_text(x + (w - UI.width(label) as i32) / 2, UI.centered_top(y, h), label, UI, on_accent(), None);
}