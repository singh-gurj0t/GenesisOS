//! Genesis's app toolkit: buttons, check boxes, text fields, text areas,
//! lists and dialogs, drawn in the desktop's "Graphite" style.
//!
//! It works "immediate mode": whenever something happens, the app draws its
//! whole window again, calling the toolkit once for each control. Each call
//! draws its control and reports what the user did to it: a button says
//! whether it was clicked, a text field whether its text changed. The app
//! keeps each text field's or list's state and hands it in; everything
//! else (hover, focus, which control the mouse pressed) the toolkit keeps.
//!
//! ```ignore
//! let mut ui = Ui::new(Window::new("Hello", 420, 120)?);
//! let mut name = TextField::new("Your name");
//! loop {
//!     if ui.next_event() == Event::Close { break; }
//!     ui.clear(ui.palette().layer);
//!     ui.text_field(1, Rect::new(20, 20, 260, 36), &mut name);
//!     if ui.button(2, Rect::new(292, 20, 108, 36), "Greet", Style::Primary) {
//!         // ...
//!     }
//!     ui.present();
//! }
//! ```
//!
//! Text controls handle typing, Backspace and Delete, the arrow keys (with
//! Shift to select and Ctrl to jump by word), Home and End, Ctrl+A to
//! select everything, Ctrl+C, Ctrl+X and Ctrl+V for the clipboard, and
//! Ctrl+Z to undo. The mouse places the cursor, drags to select, and
//! double-clicks to select a word. Text areas and lists scroll with the
//! wheel, the keys, or by dragging their scrollbar.

use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use genesis_fonts::Face;

use crate::gui::{Color, Event, Key, Window, fonts, keys};
use crate::{clipboard, set_clipboard, uptime_ms};

/// The desktop's colours. They follow the user's settings (dark or light,
/// and an accent); `Ui` keeps them up to date, and `system()` reads them.
pub mod theme {
    use crate::Color;

    pub const RADIUS: i32 = 8;
    const WHITE: Color = Color(255, 255, 255);

    /// Every colour the toolkit draws with.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Palette {
        /// The background inside apps.
        pub layer: Color,
        /// Toolbars and status bars.
        pub chrome: Color,
        /// Sidebars: this exact colour turns into frosted glass while the
        /// window is in front (the desktop swaps it for the wallpaper behind,
        /// blurred). Use it for nothing else.
        pub sidebar: Color,
        pub card: Color,
        /// Inside text fields.
        pub field: Color,
        pub stroke: Color,
        pub stroke_strong: Color,
        pub text: Color,
        pub text_secondary: Color,
        pub text_tertiary: Color,
        /// The one colour that marks what has your attention.
        pub accent: Color,
        /// Text drawn on the accent colour.
        pub on_accent: Color,
        /// Behind a selected row.
        pub selected: Color,
        /// Behind selected text.
        pub selection: Color,
        /// Mixed in over whatever the mouse is over.
        pub hover: Color,
    }

    impl Palette {
        /// The colours for `settings`, as "name=value" lines. (They match
        /// the desktop's own, in the kernel's gui::theme.)
        pub fn from_settings(settings: &str) -> Palette {
            let value = |name: &str| {
                settings.lines().find_map(|line| line.split_once('=').filter(|(n, _)| n.trim() == name).map(|(_, v)| v.trim()))
            };
            let light = value("appearance") == Some("light");
            let accent = match value("accent") {
                Some("orange" | "aurora" | "sunset") => Color(255, 140, 26),
                Some("green" | "forest") => Color(40, 180, 84),
                Some("graphite") if light => Color(48, 48, 54),
                Some("graphite") => Color(108, 108, 116),
                _ => Color(10, 122, 255),
            };
            // Dark text on light accents, light text on dark ones.
            let bright = accent.0 as u32 * 299 + accent.1 as u32 * 587 + accent.2 as u32 * 114 > 110_000;
            let on_accent = if bright { Color(24, 24, 28) } else { WHITE };
            if light {
                Palette {
                    layer: Color(246, 246, 248),
                    chrome: Color(236, 236, 241),
                    sidebar: Color(229, 229, 235),
                    card: WHITE,
                    field: WHITE,
                    stroke: Color(218, 218, 226),
                    stroke_strong: Color(190, 190, 200),
                    text: Color(24, 24, 28),
                    text_secondary: Color(98, 98, 108),
                    text_tertiary: Color(148, 148, 158),
                    accent,
                    on_accent,
                    selected: Color(222, 222, 230),
                    selection: accent.mix(WHITE, 170),
                    hover: Color(0, 0, 0),
                }
            } else {
                let layer = Color(28, 28, 32);
                Palette {
                    layer,
                    chrome: Color(38, 38, 44),
                    sidebar: Color(33, 33, 39),
                    card: Color(40, 40, 46),
                    field: Color(22, 22, 26),
                    stroke: Color(56, 56, 64),
                    stroke_strong: Color(78, 78, 88),
                    text: Color(242, 242, 247),
                    text_secondary: Color(168, 168, 178),
                    text_tertiary: Color(116, 116, 126),
                    accent,
                    on_accent,
                    selected: Color(60, 60, 68),
                    selection: accent.mix(layer, 150),
                    hover: WHITE,
                }
            }
        }
    }
    /// The colours the desktop is using now.
    pub fn system() -> Palette {
        Palette::from_settings(&crate::settings())
    }
}
use theme::{Palette, RADIUS};

const BLACK: Color = Color(0, 0, 0);
/// Two clicks this close together (in milliseconds) are a double click.
const DOUBLE_CLICK_MS: u64 = 450;
/// Ids from here up belong to the toolkit's own controls, inside dialogs.
const DIALOG_IDS: u32 = 0xFFFF_0000;
const UNDO_STEPS: usize = 200;

/// A rectangle in the window, in pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(self, (px, py): (i32, i32)) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    /// The rectangle shrunk by `by` on every side.
    pub fn inset(self, by: i32) -> Rect {
        Rect::new(self.x + by, self.y + by, self.w - 2 * by, self.h - 2 * by)
    }

    pub fn right(self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(self) -> i32 {
        self.y + self.h
    }
}

/// How a button looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// Outlined.
    Normal,
    /// Filled with the accent: the main thing to do.
    Primary,
    /// Just its label, until the mouse is over it.
    Quiet,
}

/// What happened to a text field.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FieldResponse {
    /// Its text changed.
    pub changed: bool,
    /// Enter was pressed in it.
    pub submitted: bool,
}

/// The window, and what the toolkit knows about the mouse and keyboard.
pub struct Ui {
    window: Window,
    mouse: (i32, i32),
    /// The button went down with this event, or up.
    pressed: bool,
    released: bool,
    /// The button is held down.
    held: bool,
    double_click: bool,
    /// The key pressed with this event, until a control takes it.
    key: Option<Key>,
    /// A character typed in a layout like Hindi's, until a text control
    /// takes it.
    typed: Option<char>,
    /// Rows the mouse wheel turned with this event.
    scroll: i32,
    /// When and where the last click was, for double clicks.
    last_click: (u64, i32, i32),
    /// The control that gets the keyboard.
    focus: Option<u32>,
    /// The control the mouse button went down on, while it's held.
    active: Option<u32>,
    /// Dragging a scrollbar: how far below the top of its thumb it was
    /// grabbed.
    scroll_grab: i32,
    /// Whether controls respond (not while a dialog is over them).
    enabled: bool,
    /// The colours, as the user's settings have them.
    palette: Palette,
}

impl Ui {
    pub fn new(window: Window) -> Ui {
        Ui {
            window,
            mouse: (-1, -1),
            pressed: false,
            released: false,
            held: false,
            double_click: false,
            key: None,
            typed: None,
            scroll: 0,
            last_click: (0, 0, 0),
            focus: None,
            active: None,
            scroll_grab: 0,
            enabled: true,
            palette: theme::system(),
        }
    }

    /// The colours to draw with, following the user's settings.
    pub fn palette(&self) -> Palette {
        self.palette
    }

    pub fn window(&mut self) -> &mut Window {
        &mut self.window
    }

    pub fn width(&self) -> i32 {
        self.window.width() as i32
    }

    pub fn height(&self) -> i32 {
        self.window.height() as i32
    }

    /// Waits for something to happen, and returns it.
    pub fn next_event(&mut self) -> Event {
        let event = self.window.next_event();
        self.take(event);
        event
    }

    /// The next event, if one is waiting.
    pub fn poll_event(&mut self) -> Option<Event> {
        let event = self.window.poll_event()?;
        self.take(event);
        Some(event)
    }

    /// The next event, waiting for `milliseconds` at most for one.
    pub fn wait_event(&mut self, milliseconds: u64) -> Option<Event> {
        let event = self.window.wait_event(milliseconds)?;
        self.take(event);
        Some(event)
    }

    fn take(&mut self, event: Event) {
        (self.pressed, self.released, self.double_click, self.key, self.scroll, self.typed) = (false, false, false, None, 0, None);
        match event {
            Event::MouseDown { x, y } => {
                self.mouse = (x, y);
                (self.pressed, self.held) = (true, true);
                let now = uptime_ms();
                let (at, last_x, last_y) = self.last_click;
                self.double_click = now - at < DOUBLE_CLICK_MS && (x - last_x).abs() < 5 && (y - last_y).abs() < 5;
                // A third click starts over rather than making another double.
                self.last_click = (if self.double_click { 0 } else { now }, x, y);
            }
            Event::MouseMove { x, y } => self.mouse = (x, y),
            Event::MouseUp { x, y } => {
                self.mouse = (x, y);
                (self.released, self.held) = (true, false);
            }
            Event::Key(key) => self.key = Some(key),
            Event::Text(c) => self.typed = Some(c),
            Event::Scroll(rows) => self.scroll = rows,
            Event::SettingsChanged => self.palette = theme::system(),
            Event::Close | Event::Resize { .. } | Event::Drop { .. } | Event::KeyUp(_) => {}
        }
    }

    /// Forgets the last event (its click, key or scroll), so the window can
    /// be drawn again at once (when drawing it changed something) without
    /// the event acting twice.
    pub fn forget_event(&mut self) {
        (self.pressed, self.released, self.double_click, self.key, self.scroll, self.typed) = (false, false, false, None, 0, None);
    }

    /// Shows what's been drawn. Call it once everything is drawn.
    pub fn present(&mut self) {
        self.window.present();
        if self.released {
            self.active = None;
        }
    }

    pub fn clear(&mut self, color: Color) {
        self.window.clear(color);
    }

    /// While off, controls are drawn but don't respond: for whatever is
    /// behind a dialog. `dialog` turns them back on for its own buttons.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    /// Gives control `id` the keyboard.
    pub fn focus(&mut self, id: u32) {
        self.focus = Some(id);
    }

    pub fn focused(&self) -> Option<u32> {
        self.focus
    }

    /// The key pressed, if no control has taken it.
    pub fn key(&self) -> Option<Key> {
        self.key
    }

    /// Whether Ctrl+`letter` was pressed; if so, nothing else gets it.
    pub fn shortcut(&mut self, letter: u8) -> bool {
        if self.enabled && self.key.and_then(Key::ctrl_letter) == Some(letter) {
            self.key = None;
            return true;
        }
        false
    }

    /// Whether the key `code` was pressed; if so, nothing else gets it.
    pub fn take_key(&mut self, code: u8) -> bool {
        if self.key.is_some_and(|k| k.code == code && !k.ctrl) {
            self.key = None;
            return true;
        }
        false
    }

    fn hovered(&self, rect: Rect) -> bool {
        self.enabled && rect.contains(self.mouse)
    }

    /// If the button just went down over `rect`, control `id` becomes the
    /// active one (and takes the keyboard, if `focusable`).
    fn press(&mut self, id: u32, rect: Rect, focusable: bool) -> bool {
        if self.enabled && self.pressed && rect.contains(self.mouse) {
            self.active = Some(id);
            if focusable {
                self.focus = Some(id);
            }
            return true;
        }
        false
    }

    /// Dragging the scrollbar that `scrollbar` draws at the right of
    /// `rect` for the control `id`: pressing on its thumb grabs it, and
    /// pressing beside the thumb brings it under the mouse; while the
    /// button's held, the view follows. Returns the first row to show while
    /// the scrollbar has the mouse, and whether it's under the mouse or
    /// held (to draw it stronger).
    fn drag_scrollbar(&mut self, id: u32, rect: Rect, first: usize, visible: usize, total: usize) -> (Option<usize>, bool) {
        if total <= visible {
            return (None, false);
        }
        let id = id | SCROLLBAR;
        let (top, thumb, track) = thumb(rect, first, visible, total);
        let strip = Rect::new(rect.right() - 16, rect.y + 4, 16, rect.h - 8);
        if self.press(id, strip, false) {
            let y = self.mouse.1;
            self.scroll_grab = if (top..top + thumb).contains(&y) { y - top } else { thumb / 2 };
        } else if !(self.active == Some(id) && self.held) {
            return (None, self.hovered(strip));
        }
        let room = (track - thumb).max(1) as usize;
        let offset = (self.mouse.1 - self.scroll_grab - (rect.y + 8)).clamp(0, room as i32) as usize;
        (Some(((offset * (total - visible) + room / 2) / room).min(total - visible)), true)
    }

    fn has_focus(&self, id: u32) -> bool {
        self.enabled && self.focus == Some(id)
    }

    /// Text in the toolkit's usual font, Noto Sans 14. Returns the x just
    /// past it.
    pub fn label(&mut self, x: i32, y: i32, text: &str, color: Color) -> i32 {
        self.window.draw_text_in(x, y, text, &fonts::UI, color)
    }

    /// Text in any size, such as `fonts::SUBTITLE`.
    pub fn text(&mut self, x: i32, y: i32, text: &str, face: &Face, color: Color) -> i32 {
        self.window.draw_text_in(x, y, text, face, color)
    }

    /// A card: a raised, rounded panel with a thin border.
    /// Text in any script (a Hindi song's name, say): shaped when `face`
    /// lacks its letters. Returns where it ends.
    pub fn text_any(&mut self, x: i32, y: i32, text: &str, face: &Face, color: Color) -> i32 {
        match crate::world::shaped(face, text) {
            Some(line) => {
                let width = crate::world::caret_x(&line, text.len(), text.len());
                crate::world::draw(&mut self.window, &line, x, y + face.ascent as i32, color);
                x + width
            }
            None => self.window.draw_text_in(x, y, text, face, color),
        }
    }

    pub fn card(&mut self, rect: Rect) {
        let window = &mut self.window;
        window.fill_round_rect(rect.x, rect.y, rect.w, rect.h, RADIUS, self.palette.stroke);
        window.fill_round_rect(rect.x + 1, rect.y + 1, rect.w - 2, rect.h - 2, RADIUS - 1, self.palette.card);
    }

    /// Darkens the whole window, behind a dialog.
    pub fn dim(&mut self) {
        let (width, height) = (self.width(), self.height());
        self.window.blend_rect(0, 0, width, height, Color(4, 5, 12), 150);
    }

    /// Somewhere to click that draws nothing (what's there is drawn
    /// already, as a web page's own buttons are). Returns whether it was
    /// clicked.
    pub fn area(&mut self, id: u32, rect: Rect) -> bool {
        self.press(id, rect, false);
        self.enabled && self.released && self.hovered(rect) && self.active == Some(id)
    }

    /// A button. Returns whether it was clicked.
    pub fn button(&mut self, id: u32, rect: Rect, label: &str, style: Style) -> bool {
        self.press(id, rect, false);
        let hovered = self.hovered(rect);
        let mine = self.active == Some(id);
        let down = hovered && self.held && mine;
        let clicked = self.enabled && self.released && hovered && mine;
        let shade = |color: Color| match (down, hovered) {
            (true, _) => color.mix(BLACK, 50),
            (false, true) => color.mix(self.palette.hover, 22),
            (false, false) => color,
        };
        let window = &mut self.window;
        let Rect { x, y, w, h } = rect;
        match style {
            Style::Primary => window.fill_round_rect(x, y, w, h, RADIUS, shade(self.palette.accent)),
            Style::Normal => {
                window.fill_round_rect(x, y, w, h, RADIUS, shade(self.palette.stroke_strong));
                window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS - 1, shade(self.palette.card));
            }
            Style::Quiet => {
                if hovered {
                    window.fill_round_rect(x, y, w, h, RADIUS, shade(self.palette.card));
                }
            }
        }
        let face = &fonts::UI;
        let color = match () {
            _ if style == Style::Primary => self.palette.on_accent,
            _ if self.enabled => self.palette.text,
            _ => self.palette.text_secondary,
        };
        let text_x = x + (w - face.width(label) as i32) / 2;
        window.draw_text_in(text_x, face.centered_top(y, h), label, face, color);
        clicked
    }

    /// A tile that can be chosen, such as an option in a gallery: a card
    /// with an accent outline when `chosen`. Returns whether it was
    /// clicked; draw what it shows inside it afterwards.
    pub fn tile(&mut self, id: u32, rect: Rect, chosen: bool) -> bool {
        self.press(id, rect, false);
        let hovered = self.hovered(rect);
        let clicked = self.enabled && self.released && hovered && self.active == Some(id);
        let p = self.palette;
        let Rect { x, y, w, h } = rect;
        let window = &mut self.window;
        if chosen {
            window.fill_round_rect(x, y, w, h, RADIUS + 2, p.accent);
            window.fill_round_rect(x + 2, y + 2, w - 4, h - 4, RADIUS, p.card);
        } else {
            let (border, fill) = if hovered { (p.stroke_strong, p.card.mix(p.hover, 10)) } else { (p.stroke, p.card) };
            window.fill_round_rect(x, y, w, h, RADIUS + 2, border);
            window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS + 1, fill);
        }
        clicked
    }

    /// One choice of several, side by side in a track, the chosen one
    /// filled with the accent. Returns the option clicked. Option `i` uses
    /// the id `id + i`, so leave room.
    pub fn segmented(&mut self, id: u32, rect: Rect, options: &[&str], chosen: usize) -> Option<usize> {
        let p = self.palette;
        let count = options.len().max(1) as i32;
        let segment_width = rect.w / count;
        {
            let Rect { x, y, w, h } = rect;
            self.window.fill_round_rect(x, y, w, h, RADIUS, p.stroke);
            self.window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS - 1, p.field);
        }
        let mut clicked = None;
        for (i, label) in options.iter().enumerate() {
            let segment = Rect::new(rect.x + i as i32 * segment_width, rect.y, segment_width, rect.h);
            let segment_id = id + i as u32;
            self.press(segment_id, segment, false);
            let hovered = self.hovered(segment);
            if self.enabled && self.released && hovered && self.active == Some(segment_id) {
                clicked = Some(i);
            }
            let inner = segment.inset(3);
            let color = if i == chosen {
                self.window.fill_round_rect(inner.x, inner.y, inner.w, inner.h, (RADIUS - 3).max(2), p.accent);
                p.on_accent
            } else {
                if hovered {
                    self.window.fill_round_rect(inner.x, inner.y, inner.w, inner.h, RADIUS - 3, p.card);
                }
                p.text_secondary
            };
            let face = &fonts::UI;
            let text_x = segment.x + (segment.w - face.width(label) as i32) / 2;
            self.window.draw_text_in(text_x, face.centered_top(segment.y, segment.h), label, face, color);
        }
        clicked
    }
    /// A check box with a label beside it; clicking anywhere in `rect`
    /// toggles `value`. Returns whether it changed.
    pub fn checkbox(&mut self, id: u32, rect: Rect, label: &str, value: &mut bool) -> bool {
        self.press(id, rect, false);
        let changed = self.enabled && self.released && self.hovered(rect) && self.active == Some(id);
        if changed {
            *value = !*value;
        }
        let window = &mut self.window;
        let (x, y) = (rect.x, rect.y + (rect.h - 18) / 2);
        if *value {
            window.fill_round_rect(x, y, 18, 18, 4, self.palette.accent);
            window.draw_line((x + 4, y + 9), (x + 7, y + 12), 1, self.palette.on_accent);
            window.draw_line((x + 7, y + 12), (x + 13, y + 5), 1, self.palette.on_accent);
        } else {
            window.fill_round_rect(x, y, 18, 18, 5, self.palette.stroke_strong);
            window.fill_round_rect(x + 1, y + 1, 16, 16, 4, self.palette.field);
        }
        let face = &fonts::UI;
        window.draw_text_in(x + 28, face.centered_top(rect.y, rect.h), label, face, self.palette.text);
        changed
    }

    /// A one-line text field.
    pub fn text_field(&mut self, id: u32, rect: Rect, field: &mut TextField) -> FieldResponse {
        let face = &fonts::UI;
        let text_x = rect.x + 12;
        let visible_width = rect.w - 24;
        let mut response = FieldResponse::default();

        // A secret field (a password) shows a dot for each character.
        let dot = face.width("•") as i32;
        let index_under_mouse = |field: &TextField, mouse_x: i32| {
            let x = mouse_x - text_x + field.scroll;
            if field.secret {
                let text = field.buffer.text();
                let n = ((x + dot / 2) / dot.max(1)).max(0) as usize;
                text.char_indices().nth(n).map_or(text.len(), |(i, _)| i)
            } else {
                index_at_x(face, field.buffer.text(), x)
            }
        };
        // How far across the caret before byte `offset` is.
        let measure = |field: &TextField, offset: usize| {
            let text = field.buffer.text();
            if field.secret { dot * text[..offset].chars().count() as i32 } else { caret_x(face, text, offset) }
        };
        if self.press(id, rect, true) {
            let index = index_under_mouse(field, self.mouse.0);
            if self.double_click {
                field.buffer.select_word(index);
            } else {
                field.buffer.move_to(index, false);
            }
        } else if self.active == Some(id) && self.held && !self.double_click {
            let index = index_under_mouse(field, self.mouse.0);
            field.buffer.move_to(index, true);
        }

        if self.has_focus(id)
            && let Some(key) = self.key
        {
            let taken = match key.code {
                keys::ENTER => {
                    response.submitted = true;
                    true
                }
                keys::HOME => {
                    field.buffer.move_to(0, key.shift);
                    true
                }
                keys::END => {
                    field.buffer.move_to(field.buffer.text().len(), key.shift);
                    true
                }
                // A password can't be copied out.
                _ if field.secret && matches!(key.ctrl_letter(), Some(b'c' | b'x')) => true,
                _ => match field.buffer.edit(key, false) {
                    Some(changed) => {
                        response.changed = changed;
                        true
                    }
                    None => false,
                },
            };
            if taken {
                self.key = None;
            }
        }
        if self.has_focus(id)
            && let Some(c) = self.typed.take()
        {
            let mut bytes = [0; 4];
            field.buffer.insert(c.encode_utf8(&mut bytes));
            response.changed = true;
        }

        // Scroll sideways so the cursor stays in view.
        let text = field.buffer.text();
        let cursor_x = measure(field, field.buffer.cursor());
        let text_width = measure(field, text.len());
        if cursor_x - field.scroll > visible_width {
            field.scroll = cursor_x - visible_width;
        }
        if cursor_x < field.scroll {
            field.scroll = cursor_x;
        }
        field.scroll = field.scroll.min((text_width - visible_width).max(0)).max(0);

        let focused = self.has_focus(id);
        let window = &mut self.window;
        let Rect { x, y, w, h } = rect;
        if focused {
            window.fill_round_rect(x, y, w, h, RADIUS, self.palette.accent);
        } else {
            window.fill_round_rect(x, y, w, h, RADIUS, self.palette.stroke_strong);
        }
        window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS - 1, self.palette.field);
        window.set_clip(text_x - 1, y + 1, visible_width + 3, h - 2);
        let text_y = face.centered_top(y, h);
        let line = face.ascent as i32 + face.descent as i32;
        if text.is_empty() {
            window.draw_text_in(text_x, text_y, &field.placeholder, face, self.palette.text_tertiary);
        } else {
            let selection = field.buffer.selection();
            if !selection.is_empty() {
                let start = measure(field, selection.start);
                let end = measure(field, selection.end);
                window.fill_rect(text_x + start - field.scroll, text_y, end - start, line, self.palette.selection);
            }
            let dots: String;
            let shown = if field.secret {
                dots = text.chars().map(|_| '•').collect();
                dots.as_str()
            } else {
                text
            };
            draw_row(window, text_x - field.scroll, text_y, shown, face, self.palette.text);
        }
        if focused {
            window.fill_rect(text_x + cursor_x - field.scroll, text_y + 1, 2, line - 2, self.palette.accent);
        }
        window.reset_clip();
        response
    }

    /// A text area: many lines, wrapped to its width. Returns whether the
    /// text changed.
    pub fn text_area(&mut self, id: u32, rect: Rect, area: &mut TextArea) -> bool {
        let face = &fonts::BODY;
        let line_height = face.line_height as i32 + 4;
        let text = Rect::new(rect.x + 16, rect.y + 12, rect.w - 32 - 8, rect.h - 24);
        area.layout(face, text.w);
        let visible = (text.h / line_height).max(1) as usize;

        let position_at = |area: &TextArea, (mouse_x, mouse_y): (i32, i32)| {
            let row = (area.first as i32 + (mouse_y - text.y).div_euclid(line_height)).clamp(0, area.rows.len() as i32 - 1) as usize;
            let (start, end) = area.rows[row];
            start + index_at_x(face, &area.buffer.text()[start..end], mouse_x - text.x).min(area.row_length(row))
        };
        let (dragged, strong_scrollbar) = self.drag_scrollbar(id, rect, area.first, visible, area.rows.len());
        if let Some(first) = dragged {
            area.first = first;
        } else if self.press(id, rect, true) {
            let position = position_at(area, self.mouse);
            if self.double_click {
                area.buffer.select_word(position);
            } else {
                area.buffer.move_to(position, false);
            }
            area.goal_x = None;
        } else if self.active == Some(id) && self.held && !self.double_click {
            let position = position_at(area, self.mouse);
            area.buffer.move_to(position, true);
            area.keep_cursor_visible(visible);
        }
        if self.hovered(rect) && self.scroll != 0 {
            area.first = area.first.saturating_add_signed(self.scroll as isize * 3);
        }
        if area.reveal {
            area.reveal = false;
            area.keep_cursor_visible(visible);
        }

        let mut changed = false;
        if self.has_focus(id)
            && let Some(key) = self.key
        {
            let moved = match key.code {
                keys::UP => area.move_rows(face, -1, key.shift),
                keys::DOWN => area.move_rows(face, 1, key.shift),
                keys::PAGE_UP => area.move_rows(face, -(visible as isize - 1).max(1), key.shift),
                keys::PAGE_DOWN => area.move_rows(face, (visible as isize - 1).max(1), key.shift),
                keys::HOME => {
                    let row = area.row_of(area.buffer.cursor());
                    let target = if key.ctrl { 0 } else { area.rows[row].0 };
                    area.buffer.move_to(target, key.shift);
                    true
                }
                keys::END => {
                    let row = area.row_of(area.buffer.cursor());
                    let target = if key.ctrl { area.buffer.text().len() } else { area.rows[row].0 + area.row_length(row) };
                    area.buffer.move_to(target, key.shift);
                    true
                }
                _ => false,
            };
            if moved {
                if !matches!(key.code, keys::UP | keys::DOWN | keys::PAGE_UP | keys::PAGE_DOWN) {
                    area.goal_x = None;
                }
                self.key = None;
                area.keep_cursor_visible(visible);
            } else if let Some(edited) = area.buffer.edit(key, true) {
                changed = edited;
                self.key = None;
                area.goal_x = None;
                area.layout(face, text.w);
                area.keep_cursor_visible(visible);
            }
        }
        if self.has_focus(id)
            && let Some(c) = self.typed.take()
        {
            let mut bytes = [0; 4];
            area.buffer.insert(c.encode_utf8(&mut bytes));
            changed = true;
            area.goal_x = None;
            area.layout(face, text.w);
            area.keep_cursor_visible(visible);
        }
        area.first = area.first.min(area.rows.len().saturating_sub(visible));

        let focused = self.has_focus(id);
        let window = &mut self.window;
        if area.framed {
            let Rect { x, y, w, h } = rect;
            window.fill_round_rect(x, y, w, h, RADIUS, if focused { self.palette.accent } else { self.palette.stroke_strong });
            window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS - 1, self.palette.field);
        }
        window.set_clip(text.x - 1, text.y, text.w + 3, text.h);
        let content = area.buffer.text();
        let selection = area.buffer.selection();
        let cursor_row = area.row_of(area.buffer.cursor());
        for (row, &(start, end)) in area.rows.iter().enumerate().skip(area.first).take(visible + 1) {
            let y = text.y + (row - area.first) as i32 * line_height;
            if selection.start < end + 1 && selection.end > start && !selection.is_empty() {
                let from = selection.start.clamp(start, end);
                let to = selection.end.clamp(start, end);
                let row_text = &content[start..end];
                let left = caret_x(face, row_text, from - start);
                let mut right = caret_x(face, row_text, to - start);
                // A selected line break shows as a little extra.
                if selection.end > end && content[end..].starts_with('\n') {
                    right += 6;
                }
                window.fill_rect(text.x + left, y, right - left, line_height, self.palette.selection);
            }
            draw_row(window, text.x, y + 2, &content[start..end], face, self.palette.text);
            if focused && row == cursor_row {
                let x = caret_x(face, &content[start..end], area.buffer.cursor() - start);
                window.fill_rect(text.x + x, y + 3, 2, line_height - 6, self.palette.accent);
            }
        }
        if content.is_empty() {
            window.draw_text_in(text.x + 4, text.y + 2, &area.placeholder, face, self.palette.text_tertiary);
        }
        window.reset_clip();
        let color = if strong_scrollbar { self.palette.text_secondary } else { self.palette.text_tertiary };
        scrollbar(window, rect, area.first, visible, area.rows.len(), color);
        changed
    }

    /// A list of rows, each a label with optional detail on the right.
    /// Clicking selects a row; double-clicking it, or pressing Enter,
    /// returns it.
    pub fn list(&mut self, id: u32, rect: Rect, items: &[(&str, &str)], state: &mut ListState) -> Option<usize> {
        const ROW: i32 = 34;
        let visible = ((rect.h - 8) / ROW).max(1) as usize;
        let row_at = |state: &ListState, y: i32| {
            let row = (y - rect.y - 4).div_euclid(ROW);
            usize::try_from(row).ok().map(|r| r + state.first).filter(|&i| i < items.len())
        };
        let mut chosen = None;
        let (dragged, strong_scrollbar) = self.drag_scrollbar(id, rect, state.first, visible, items.len());
        if let Some(first) = dragged {
            state.first = first;
        } else if self.press(id, rect, true)
            && let Some(index) = row_at(state, self.mouse.1)
        {
            state.selected = Some(index);
            if self.double_click {
                chosen = Some(index);
            }
        }
        if self.hovered(rect) && self.scroll != 0 {
            state.first = state.first.saturating_add_signed(self.scroll as isize * 3);
        }
        if self.has_focus(id)
            && let Some(key) = self.key
            && !items.is_empty()
        {
            let last = items.len() - 1;
            let taken = match key.code {
                keys::UP => Some(state.selected.map_or(0, |s| s.saturating_sub(1))),
                keys::DOWN => Some(state.selected.map_or(0, |s| (s + 1).min(last))),
                keys::HOME => Some(0),
                keys::END => Some(last),
                keys::ENTER => {
                    chosen = state.selected;
                    state.selected
                }
                _ => None,
            };
            if let Some(index) = taken {
                state.selected = Some(index);
                self.key = None;
                if index < state.first {
                    state.first = index;
                } else if index >= state.first + visible {
                    state.first = index + 1 - visible;
                }
            }
        }
        state.first = state.first.min(items.len().saturating_sub(visible));
        let hovered = if self.hovered(rect) { row_at(state, self.mouse.1) } else { None };

        let focused = self.has_focus(id);
        let window = &mut self.window;
        let Rect { x, y, w, h } = rect;
        window.fill_round_rect(x, y, w, h, RADIUS, if focused { self.palette.stroke_strong } else { self.palette.stroke });
        window.fill_round_rect(x + 1, y + 1, w - 2, h - 2, RADIUS - 1, self.palette.field);
        window.set_clip(x + 1, y + 1, w - 2, h - 2);
        let face = &fonts::UI;
        for (index, (label, detail)) in items.iter().enumerate().skip(state.first).take(visible + 1) {
            let row_y = y + 4 + (index - state.first) as i32 * ROW;
            if state.selected == Some(index) {
                window.fill_round_rect(x + 4, row_y, w - 16, ROW - 2, 6, self.palette.selected);
                window.fill_round_rect(x + 4, row_y + 9, 3, ROW - 20, 1, self.palette.accent);
            } else if hovered == Some(index) {
                window.fill_round_rect(x + 4, row_y, w - 16, ROW - 2, 6, self.palette.card);
            }
            let text_y = face.centered_top(row_y, ROW - 2);
            draw_row(window, x + 16, text_y, label, face, self.palette.text);
            let detail_x = x + w - 20 - face.width(detail) as i32;
            window.draw_text_in(detail_x, text_y, detail, face, self.palette.text_secondary);
        }
        if items.is_empty() {
            window.draw_text_in(x + 16, y + 14, "Nothing here.", face, self.palette.text_tertiary);
        }
        window.reset_clip();
        let color = if strong_scrollbar { self.palette.text_secondary } else { self.palette.text_tertiary };
        scrollbar(window, rect, state.first, visible, items.len(), color);
        chosen
    }

    /// A message in a box over the window, with a button for each answer.
    /// Returns the answer chosen: by clicking, or Enter for the first and
    /// Escape for the last. Draw the rest of the window first, with
    /// `set_enabled(false)` so it doesn't respond.
    pub fn dialog(&mut self, title: &str, message: &str, answers: &[&str]) -> Option<usize> {
        self.dim();
        self.enabled = true;
        let (width, height) = (self.width(), self.height());
        let body = &fonts::BODY;
        let lines = wrap(message, body, 392);
        let box_height = 140 + lines.len() as i32 * 22;
        let dialog = Rect::new((width - 440) / 2, (height - box_height) / 2, 440, box_height);
        self.card(dialog);
        self.text(dialog.x + 24, dialog.y + 20, title, &fonts::SUBTITLE, self.palette.text);
        for (i, &(start, end)) in lines.iter().enumerate() {
            self.text(dialog.x + 24, dialog.y + 56 + i as i32 * 22, &message[start..end], body, self.palette.text_secondary);
        }
        let mut chosen = None;
        let mut x = dialog.right() - 24;
        for (i, answer) in answers.iter().enumerate().rev() {
            let button_width = (fonts::UI.width(answer) as i32 + 32).max(96);
            x -= button_width;
            let button = Rect::new(x, dialog.bottom() - 56, button_width, 36);
            let style = if i == 0 { Style::Primary } else { Style::Normal };
            if self.button(DIALOG_IDS + i as u32, button, answer, style) {
                chosen = Some(i);
            }
            x -= 8;
        }
        if self.take_key(keys::ENTER) {
            chosen = Some(0);
        }
        if self.take_key(keys::ESCAPE) {
            chosen = answers.len().checked_sub(1);
        }
        chosen
    }
}

/// Added to a control's id for its scrollbar's (apps' ids are small).
const SCROLLBAR: u32 = 1 << 31;

/// A thin scrollbar at the right of `rect`, when there's more than fits
/// (`Ui::drag_scrollbar` drags it).
fn scrollbar(window: &mut Window, rect: Rect, first: usize, visible: usize, total: usize, color: Color) {
    if total <= visible {
        return;
    }
    let (top, thumb, _) = thumb(rect, first, visible, total);
    window.fill_round_rect(rect.right() - 9, top, 4, thumb, 2, color);
}

/// Where a scrollbar's thumb is (its top), how tall, and the track's
/// height.
fn thumb(rect: Rect, first: usize, visible: usize, total: usize) -> (i32, i32, i32) {
    let track = (rect.h - 16).max(1);
    let thumb = (track as usize * visible / total).max(28).min(track as usize) as i32;
    let first = first.min(total - visible);
    let top = rect.y + 8 + ((track - thumb) as usize * first / (total - visible)) as i32;
    (top, thumb, track)
}

/// Which byte of `text` is nearest `x` pixels from its start.
fn index_at(face: &Face, text: &str, x: i32) -> usize {
    let mut found = None;
    let mut byte = 0;
    face.layout(text, |offset, glyph, c| {
        if found.is_none() && x < offset + (glyph.advance as i32 >> 7) {
            found = Some(byte);
        }
        byte += c.len_utf8();
    });
    found.unwrap_or(text.len())
}

/// How far across `text` (one row) the caret before byte `offset` is, in
/// pixels: shaped, if it has letters `face` lacks (Hindi, say).
fn caret_x(face: &Face, text: &str, offset: usize) -> i32 {
    match crate::world::shaped(face, text) {
        Some(line) => crate::world::caret_x(&line, offset, text.len()),
        None => face.width(&text[..offset.min(text.len())]) as i32,
    }
}

/// The byte in `text` (one row) nearest `x` pixels across.
fn index_at_x(face: &Face, text: &str, x: i32) -> usize {
    match crate::world::shaped(face, text) {
        Some(line) => crate::world::offset_at(&line, x).min(text.len()),
        None => index_at(face, text, x),
    }
}

/// Draws `text` (one row) with its top at `y`: shaped, if it has letters
/// `face` lacks.
fn draw_row(window: &mut Window, x: i32, y: i32, text: &str, face: &Face, color: Color) {
    match crate::world::shaped(face, text) {
        Some(line) => crate::world::draw(window, &line, x, y + face.ascent as i32, color),
        None => {
            window.draw_text_in(x, y, text, face, color);
        }
    }
}

/// Cuts `text` into rows that fit in `width` pixels, breaking after spaces
/// where it can and at every line break. Returns each row's byte range.
fn wrap(text: &str, face: &Face, width: i32) -> Vec<(usize, usize)> {
    let limit = width.max(1) * 64; // advances are in 1/64ths of a pixel
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        if let Some(shaped) = crate::world::wrap(face, line, width) {
            rows.extend(shaped.into_iter().map(|(start, end)| (line_start + start, line_start + end)));
            line_start += line.len() + 1;
            continue;
        }
        let (mut row_start, mut x, mut last_break) = (0, 0, None);
        for (i, c) in line.char_indices() {
            let advance = face.glyph(c).advance as i32;
            if x + advance > limit && i > row_start {
                let cut = last_break.filter(|&b| b > row_start).unwrap_or(i);
                rows.push((line_start + row_start, line_start + cut));
                row_start = cut;
                x = line[cut..i].chars().map(|c| face.glyph(c).advance as i32).sum();
                last_break = None;
            }
            x += advance;
            if c == ' ' {
                last_break = Some(i + 1);
            }
        }
        rows.push((line_start + row_start, line_start + line.len()));
        line_start += line.len() + 1;
    }
    rows
}

/// Text being edited: the text, the cursor and selection, and the undo
/// history. Text fields and text areas each have one.
pub struct TextBuffer {
    text: String,
    cursor: usize,
    /// The other end of the selection (equal to `cursor` when there's none).
    anchor: usize,
    /// Goes up with every change, so layouts know when to redo themselves.
    version: u64,
    undo: Vec<(String, usize)>,
    /// The last change was typing, so more typing joins its undo step.
    typing: bool,
}

impl Default for TextBuffer {
    fn default() -> TextBuffer {
        TextBuffer::new()
    }
}

impl TextBuffer {
    pub fn new() -> TextBuffer {
        TextBuffer { text: String::new(), cursor: 0, anchor: 0, version: 0, undo: Vec::new(), typing: false }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text, with the cursor at the start and no undo history.
    pub fn set_text(&mut self, text: String) {
        self.text = text;
        (self.cursor, self.anchor, self.typing) = (0, 0, false);
        self.undo.clear();
        self.version += 1;
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Moves the cursor to byte `position`; with `extend`, the selection
    /// stretches to follow it.
    pub fn move_to(&mut self, position: usize, extend: bool) {
        self.cursor = self.boundary(position.min(self.text.len()));
        if !extend {
            self.anchor = self.cursor;
        }
        self.typing = false;
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.cursor) = (0, self.text.len());
    }

    /// Selects the word around byte `position`.
    pub fn select_word(&mut self, position: usize) {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let start = self.text[..position].rfind(|c: char| !is_word(c)).map_or(0, |i| i + 1);
        let end = self.text[position..].find(|c: char| !is_word(c)).map_or(self.text.len(), |i| position + i);
        (self.anchor, self.cursor) = (start, end);
    }

    /// Inserts `text` in place of the selection.
    pub fn insert(&mut self, text: &str) {
        let typing = text.chars().count() == 1 && text != "\n";
        self.remember(typing);
        let selection = self.selection();
        self.text.replace_range(selection.clone(), text);
        self.cursor = selection.start + text.len();
        self.anchor = self.cursor;
        self.version += 1;
    }

    /// Takes back the last change. Returns whether there was one.
    pub fn undo(&mut self) -> bool {
        let Some((text, cursor)) = self.undo.pop() else { return false };
        self.text = text;
        (self.cursor, self.anchor, self.typing) = (cursor, cursor, false);
        self.version += 1;
        true
    }

    /// Saves the text for undo, unless this is more typing after typing.
    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            if self.undo.len() == UNDO_STEPS {
                self.undo.remove(0);
            }
            self.undo.push((self.text.clone(), self.cursor));
        }
        self.typing = typing;
    }

    /// The nearest character boundary at or before `position`.
    fn boundary(&self, mut position: usize) -> usize {
        while !self.text.is_char_boundary(position) {
            position -= 1;
        }
        position
    }

    fn previous(&self, position: usize) -> usize {
        self.text[..position].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self, position: usize) -> usize {
        self.text[position..].chars().next().map_or(position, |c| position + c.len_utf8())
    }

    /// The start of the word before `position`.
    fn word_left(&self, position: usize) -> usize {
        let before = self.text[..position].trim_end_matches(|c: char| !c.is_alphanumeric());
        before.rfind(|c: char| !c.is_alphanumeric()).map_or(0, |i| i + 1)
    }

    /// The end of the word after `position`.
    fn word_right(&self, position: usize) -> usize {
        let after = &self.text[position..];
        let skipped = after.len() - after.trim_start_matches(|c: char| !c.is_alphanumeric()).len();
        let rest = &after[skipped..];
        position + skipped + rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len())
    }

    /// Deletes `range`, or the selection if there is one.
    fn delete(&mut self, range: Range<usize>) -> bool {
        let range = if self.selection().is_empty() { range } else { self.selection() };
        if range.is_empty() {
            return false;
        }
        self.remember(false);
        self.text.replace_range(range.clone(), "");
        (self.cursor, self.anchor) = (range.start, range.start);
        self.version += 1;
        true
    }

    /// Handles the keys every text control treats alike. Returns whether
    /// the text changed, or `None` if the key isn't one of these.
    pub fn edit(&mut self, key: Key, multiline: bool) -> Option<bool> {
        if let Some(letter) = key.ctrl_letter() {
            return match letter {
                b'a' => {
                    self.select_all();
                    Some(false)
                }
                b'c' | b'x' => {
                    if self.selection().is_empty() {
                        return Some(false);
                    }
                    set_clipboard(self.selected());
                    Some(letter == b'x' && self.delete(0..0))
                }
                b'v' => {
                    let pasted = clipboard().replace('\r', "");
                    let pasted = if multiline { pasted.as_str() } else { pasted.lines().next().unwrap_or("") };
                    if pasted.is_empty() {
                        return Some(false);
                    }
                    self.typing = false;
                    self.insert(pasted);
                    Some(true)
                }
                b'z' => Some(self.undo()),
                _ => None,
            };
        }
        let cursor = self.cursor;
        match key.code {
            keys::BACKSPACE => {
                let start = if key.ctrl { self.word_left(cursor) } else { self.previous(cursor) };
                Some(self.delete(start..cursor))
            }
            keys::DELETE => {
                let end = if key.ctrl { self.word_right(cursor) } else { self.next(cursor) };
                Some(self.delete(cursor..end))
            }
            keys::LEFT => {
                let target = match () {
                    _ if !self.selection().is_empty() && !key.shift => self.selection().start,
                    _ if key.ctrl => self.word_left(cursor),
                    _ => self.previous(cursor),
                };
                self.move_to(target, key.shift);
                Some(false)
            }
            keys::RIGHT => {
                let target = match () {
                    _ if !self.selection().is_empty() && !key.shift => self.selection().end,
                    _ if key.ctrl => self.word_right(cursor),
                    _ => self.next(cursor),
                };
                self.move_to(target, key.shift);
                Some(false)
            }
            keys::ENTER if multiline => {
                self.insert("\n");
                Some(true)
            }
            keys::TAB if multiline => {
                self.insert("    ");
                Some(true)
            }
            _ => {
                let c = key.character()?;
                let mut bytes = [0; 4];
                self.insert(c.encode_utf8(&mut bytes));
                Some(true)
            }
        }
    }
}

/// A one-line text field's state.
pub struct TextField {
    pub buffer: TextBuffer,
    /// Shown, faintly, while the field is empty.
    pub placeholder: String,
    /// Shows dots in place of the text, and won't copy it: for passwords.
    pub secret: bool,
    /// How far the text is scrolled sideways, in pixels.
    scroll: i32,
}

impl TextField {
    pub fn new(placeholder: &str) -> TextField {
        TextField { buffer: TextBuffer::new(), placeholder: String::from(placeholder), secret: false, scroll: 0 }
    }

    /// A field for a password.
    pub fn secret(placeholder: &str) -> TextField {
        TextField { secret: true, ..TextField::new(placeholder) }
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn set_text(&mut self, text: &str) {
        self.buffer.set_text(String::from(text));
        let end = self.buffer.text().len();
        self.buffer.move_to(end, false);
    }
}

/// A text area's state: its text, and how it's laid out and scrolled.
pub struct TextArea {
    pub buffer: TextBuffer,
    pub placeholder: String,
    /// Draw a border around it (for forms); without, it's a plain page.
    pub framed: bool,
    /// Each row's byte range, and the buffer version and width they were
    /// worked out for.
    rows: Vec<(usize, usize)>,
    rows_for: (u64, i32),
    /// The first row shown.
    first: usize,
    /// How far across the cursor aims when moving up and down, in pixels.
    goal_x: Option<i32>,
    /// Scroll to the cursor when next drawn (after `select`).
    reveal: bool,
}

impl TextArea {
    pub fn new(placeholder: &str) -> TextArea {
        TextArea {
            buffer: TextBuffer::new(),
            placeholder: String::from(placeholder),
            framed: false,
            rows: alloc::vec![(0, 0)],
            rows_for: (u64::MAX, 0),
            first: 0,
            goal_x: None,
            reveal: false,
        }
    }

    /// Selects bytes `range` (a match found, say), scrolling to it when
    /// next drawn.
    pub fn select(&mut self, range: Range<usize>) {
        self.buffer.move_to(range.start, false);
        self.buffer.move_to(range.end, true);
        (self.reveal, self.goal_x) = (true, None);
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn set_text(&mut self, text: String) {
        self.buffer.set_text(text);
        (self.first, self.goal_x) = (0, None);
    }

    /// The cursor's line and column, counting from 1.
    pub fn cursor_position(&self) -> (usize, usize) {
        let before = &self.buffer.text()[..self.buffer.cursor()];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
        (line, column)
    }

    fn layout(&mut self, face: &Face, width: i32) {
        if self.rows_for != (self.buffer.version(), width) {
            self.rows = wrap(self.buffer.text(), face, width);
            self.rows_for = (self.buffer.version(), width);
        }
    }

    /// The row the byte at `position` is in.
    fn row_of(&self, position: usize) -> usize {
        self.rows.partition_point(|&(start, _)| start <= position).saturating_sub(1)
    }

    /// How many bytes of row `row` the cursor can be within: a row that
    /// wrapped after a space stops before it.
    fn row_length(&self, row: usize) -> usize {
        let (start, end) = self.rows[row];
        let wrapped = row + 1 < self.rows.len() && self.rows[row + 1].0 == end;
        if wrapped && end > start && self.buffer.text()[..end].ends_with(' ') { end - start - 1 } else { end - start }
    }

    /// Moves the cursor `rows` rows up (negative) or down, aiming for the
    /// same spot across.
    fn move_rows(&mut self, face: &Face, rows: isize, extend: bool) -> bool {
        let text = self.buffer.text();
        let row = self.row_of(self.buffer.cursor());
        let (start, _) = self.rows[row];
        let goal = self.goal_x.unwrap_or_else(|| caret_x(face, &text[start..self.rows[row].1], self.buffer.cursor() - start));
        let target_row = row.saturating_add_signed(rows).min(self.rows.len() - 1);
        let position = if rows < 0 && row == 0 {
            0
        } else if rows > 0 && row == self.rows.len() - 1 {
            text.len()
        } else {
            let (target_start, target_end) = self.rows[target_row];
            target_start + index_at_x(face, &text[target_start..target_end], goal).min(self.row_length(target_row))
        };
        self.buffer.move_to(position, extend);
        self.goal_x = Some(goal);
        true
    }

    fn keep_cursor_visible(&mut self, visible: usize) {
        let row = self.row_of(self.buffer.cursor());
        if row < self.first {
            self.first = row;
        } else if row >= self.first + visible {
            self.first = row + 1 - visible;
        }
    }
}

/// A list's state: which row is selected, and how far it's scrolled.
#[derive(Default)]
pub struct ListState {
    pub selected: Option<usize>,
    first: usize,
}

impl ListState {
    /// A list scrolled to the top, with row `selected` selected.
    pub fn new(selected: Option<usize>) -> ListState {
        ListState { selected, first: 0 }
    }
}
