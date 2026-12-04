//! A painting program in a window of its own: pick a colour and a brush
//! from the toolbar, and drag the mouse to paint. C clears the canvas, S
//! saves it as painting.bmp in the current folder, and 1-3 pick a brush.

#![no_std]
#![no_main]

use genesis::gui::fonts;
use genesis::ui::theme::{self, Palette};
use genesis::{Color, Event, File, Key, Window};

genesis::entry!(main);

const WIDTH: usize = 680;
const HEIGHT: usize = 480;
const TOOLBAR: i32 = 52;
const STATUS_BAR: i32 = 28;
/// The canvas lies between the toolbar and the status bar.
const CANVAS_BOTTOM: i32 = HEIGHT as i32 - STATUS_BAR;

const PALETTE: [Color; 10] = [
    Color(28, 27, 25),
    Color(206, 74, 58),
    Color(242, 113, 28),
    Color(232, 182, 64),
    Color(88, 152, 102),
    Color(64, 150, 160),
    Color(70, 120, 196),
    Color(120, 96, 160),
    Color(196, 98, 128),
    Color(255, 255, 255), // doubles as an eraser
];
const SWATCH_STEP: i32 = 32;
const SWATCH_RADIUS: i32 = 11;
const BRUSHES: [i32; 3] = [2, 4, 8];
const BUTTON: i32 = 32;
const BRUSHES_LEFT: i32 = 20 + PALETTE.len() as i32 * SWATCH_STEP + 12;
const CLEAR_LEFT: i32 = BRUSHES_LEFT + BRUSHES.len() as i32 * (BUTTON + 4) + 12;
const SAVE_LEFT: i32 = CLEAR_LEFT + 72;
const TEXT_BUTTON_WIDTH: i32 = 64;


const PAPER: Color = Color(255, 255, 255);
const SAVE_AS: &str = "painting.bmp";

struct Paint {
    /// The desktop's colours, from the user's settings.
    colors: Palette,
    window: Window,
    color: usize,
    brush: usize,
    /// Where the last stroke left off, while the button is held.
    last: Option<(i32, i32)>,
    status: &'static str,
}

fn main() {
    let window = match Window::new("Paint", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("paint: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    let mut paint = Paint {
        colors: theme::system(),
        window,
        color: 6,
        brush: 1,
        last: None,
        status: "Pick a colour and drag to paint.",
    };
    paint.window.clear(PAPER);
    paint.draw_bars();
    paint.window.present();

    loop {
        match paint.window.next_event() {
            Event::Close => break,
            Event::SettingsChanged => paint.colors = theme::system(),
            Event::MouseDown { x, y } if y < TOOLBAR => paint.toolbar_click(x, y),
            Event::MouseDown { y, .. } if y >= CANVAS_BOTTOM => continue,
            Event::MouseDown { x, y } => {
                paint.stroke((x, y), (x, y));
                paint.last = Some((x, y));
            }
            Event::MouseMove { x, y } => match paint.last {
                Some(last) => {
                    paint.stroke(last, (x, y));
                    paint.last = Some((x, y));
                }
                None => continue,
            },
            Event::MouseUp { .. } => paint.last = None,
            Event::Key(Key { code: b'c' | b'C', .. }) => paint.clear(),
            Event::Key(Key { code: b's' | b'S', .. }) => paint.save(),
            Event::Key(Key { code: key @ b'1'..=b'3', .. }) => paint.brush = (key - b'1') as usize,
            _ => continue,
        }
        paint.draw_bars();
        paint.window.present();
    }
}

fn inside(x: i32, y: i32, left: i32, width: i32) -> bool {
    (left..left + width).contains(&x) && (10..10 + BUTTON).contains(&y)
}

impl Paint {
    fn stroke(&mut self, from: (i32, i32), to: (i32, i32)) {
        let (color, radius) = (PALETTE[self.color], BRUSHES[self.brush]);
        self.window.draw_line(from, to, radius, color);
    }

    fn clear(&mut self) {
        self.window.fill_rect(0, TOOLBAR, WIDTH as i32, CANVAS_BOTTOM - TOOLBAR, PAPER);
        self.status = "Cleared.";
    }

    fn toolbar_click(&mut self, x: i32, y: i32) {
        if let Some(i) = (0..PALETTE.len()).find(|&i| (x - swatch_center(i)).abs() <= SWATCH_RADIUS + 3) {
            self.color = i;
        } else if let Some(i) = (0..BRUSHES.len()).find(|&i| inside(x, y, brush_left(i), BUTTON)) {
            self.brush = i;
        } else if inside(x, y, CLEAR_LEFT, TEXT_BUTTON_WIDTH) {
            self.clear();
        } else if inside(x, y, SAVE_LEFT, TEXT_BUTTON_WIDTH) {
            self.save();
        }
    }

    /// A rounded button with a thin border; accent-tinted when `selected`.
    fn button(&mut self, left: i32, width: i32, selected: bool) {
        let (border, fill) = if selected { (self.colors.accent, self.colors.selected) } else { (self.colors.stroke_strong, self.colors.card) };
        self.window.fill_round_rect(left, 10, width, BUTTON, 6, border);
        self.window.fill_round_rect(left + 1, 11, width - 2, BUTTON - 2, 5, fill);
    }

    fn text_button(&mut self, left: i32, label: &str) {
        self.button(left, TEXT_BUTTON_WIDTH, false);
        let x = left + (TEXT_BUTTON_WIDTH - fonts::UI.width(label) as i32) / 2;
        self.window.draw_text(x, fonts::UI.centered_top(10, BUTTON), label, self.colors.text);
    }

    /// Draws the toolbar and status bar, over any paint that strayed onto them.
    fn draw_bars(&mut self) {
        let w = WIDTH as i32;
        self.window.fill_rect(0, 0, w, TOOLBAR, self.colors.chrome);
        self.window.fill_rect(0, TOOLBAR - 1, w, 1, self.colors.stroke);
        for (i, &color) in PALETTE.iter().enumerate() {
            let cx = swatch_center(i);
            if i == self.color {
                self.window.fill_circle(cx, 26, SWATCH_RADIUS + 3, self.colors.accent);
                self.window.fill_circle(cx, 26, SWATCH_RADIUS + 1, self.colors.chrome);
            }
            // A thin rim keeps dark colours visible on the dark toolbar.
            self.window.fill_circle(cx, 26, SWATCH_RADIUS, self.colors.stroke_strong);
            self.window.fill_circle(cx, 26, SWATCH_RADIUS - 1, color);
        }
        for (i, &radius) in BRUSHES.iter().enumerate() {
            let left = brush_left(i);
            self.button(left, BUTTON, i == self.brush);
            self.window.fill_circle(left + BUTTON / 2, 26, radius, self.colors.text);
        }
        self.text_button(CLEAR_LEFT, "Clear");
        self.text_button(SAVE_LEFT, "Save");

        let top = CANVAS_BOTTOM;
        self.window.fill_rect(0, top, w, STATUS_BAR, self.colors.chrome);
        self.window.fill_rect(0, top, w, 1, self.colors.stroke);
        let text_y = fonts::CAPTION.centered_top(top, STATUS_BAR);
        self.window.draw_text_in(12, text_y, self.status, &fonts::CAPTION, self.colors.text_secondary);
        let hint = "C clears · S saves · 1–3 pick a brush";
        let x = w - 12 - fonts::CAPTION.width(hint) as i32;
        self.window.draw_text_in(x, text_y, hint, &fonts::CAPTION, self.colors.text_secondary);
    }

    /// Saves the canvas as a 24-bit BMP picture.
    fn save(&mut self) {
        self.status = match self.write_bmp() {
            Ok(()) => "Saved painting.bmp in this folder.",
            Err(_) => "Couldn't save painting.bmp.",
        };
    }

    fn write_bmp(&mut self) -> genesis::Result<()> {
        const HEADER: u32 = 54;
        let (width, height) = (WIDTH as u32, (CANVAS_BOTTOM - TOOLBAR) as u32);
        let row_bytes = (width * 3).next_multiple_of(4);
        let size = HEADER + row_bytes * height;

        let mut header = [0u8; HEADER as usize];
        let mut put = |at: usize, value: u32, bytes: usize| header[at..at + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        put(0, u32::from_le_bytes([b'B', b'M', 0, 0]), 2);
        put(2, size, 4);
        put(10, HEADER, 4); // where the pixels start
        put(14, 40, 4); // the size of the info header
        put(18, width, 4);
        put(22, height, 4); // positive: rows go bottom to top
        put(26, 1, 2); // planes
        put(28, 24, 2); // bits per pixel
        put(34, row_bytes * height, 4);
        put(38, 2835, 4); // 72 dots per inch, in dots per metre
        put(42, 2835, 4);

        let mut file = File::create(SAVE_AS)?;
        file.write_bytes(&header)?;
        let mut row = [0u8; WIDTH * 3 + 4];
        for y in (TOOLBAR..CANVAS_BOTTOM).rev() {
            for x in 0..WIDTH {
                let Color(r, g, b) = self.window.pixel(x as i32, y).unwrap_or(PAPER);
                row[x * 3..x * 3 + 3].copy_from_slice(&[b, g, r]);
            }
            file.write_bytes(&row[..row_bytes as usize])?;
        }
        file.close()
    }
}

fn swatch_center(i: usize) -> i32 {
    20 + SWATCH_RADIUS + i as i32 * SWATCH_STEP
}

fn brush_left(i: usize) -> i32 {
    BRUSHES_LEFT + i as i32 * (BUTTON + 4)
}
