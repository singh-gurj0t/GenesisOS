//! Balls bouncing around a window, about 50 frames a second. Click to add
//! a ball where you clicked, press Space to add one anywhere, and C to
//! start over; hold an arrow key to blow the balls that way (it follows
//! keys held, as games do). The window can be resized, and the balls fill
//! it.

#![no_std]
#![no_main]

use core::fmt::Write;

use genesis::gui::scancodes;
use genesis::ui::theme::{self, Palette};
use genesis::{Color, Event, Key, Window};

genesis::entry!(main);

const WIDTH: usize = 520;
const HEIGHT: usize = 340;
/// Positions and speeds are kept in 1/16ths of a pixel.
const SCALE: i32 = 16;
const GRAVITY: i32 = 6;
/// How hard an arrow key held blows, each frame, and the fastest it blows
/// a ball sideways.
const WIND: i32 = 5;
const MAX_SPEED: i32 = 360;
const MAX_BALLS: usize = 16;
const FRAME_MS: u64 = 16;
const COLORS: [Color; 6] = [
    Color(206, 74, 58),
    Color(232, 182, 64),
    Color(88, 152, 102),
    Color(70, 120, 196),
    Color(242, 113, 28),
    Color(196, 98, 128),
];

#[derive(Clone, Copy)]
struct Ball {
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    radius: i32,
    color: Color,
}

/// A small pseudo-random number generator (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self, below: u32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as i32
    }
}

/// Formats short text into a fixed buffer.
struct Text {
    bytes: [u8; 64],
    len: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let count = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + count].copy_from_slice(&s.as_bytes()[..count]);
        self.len += count;
        Ok(())
    }
}

fn main() {
    let mut window = match Window::new("Bounce", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("bounce: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.set_resizable(240, 160);
    window.track_keys();
    let mut random = Random(genesis::uptime_ms() | 1);
    let mut balls = [Ball { x: 0, y: 0, dx: 0, dy: 0, radius: 0, color: Color::BLACK }; MAX_BALLS];
    let mut count = 0;
    let size = |window: &Window| (window.width() as i32, window.height() as i32);
    for _ in 0..5 {
        add_ball(&mut balls, &mut count, &mut random, None, size(&window));
    }

    let mut colors = theme::system();
    let (mut frames, mut fps, mut second_started) = (0, 0, genesis::uptime_ms());
    // The arrow keys held: left, right, up, down.
    let mut held = [false; 4];
    let arrow = |scancode: u16| [scancodes::LEFT, scancodes::RIGHT, scancodes::UP, scancodes::DOWN].iter().position(|&s| s == scancode);
    loop {
        while let Some(event) = window.poll_event() {
            match event {
                Event::Close => return,
                Event::MouseDown { x, y } => add_ball(&mut balls, &mut count, &mut random, Some((x, y)), size(&window)),
                Event::Key(Key { scancode, .. }) if arrow(scancode).is_some() => held[arrow(scancode).unwrap_or(0)] = true,
                Event::KeyUp(Key { scancode, .. }) if arrow(scancode).is_some() => held[arrow(scancode).unwrap_or(0)] = false,
                Event::Key(Key { code: b' ', .. }) => add_ball(&mut balls, &mut count, &mut random, None, size(&window)),
                Event::Key(Key { code: b'c' | b'C', .. }) => count = 0,
                Event::SettingsChanged => colors = theme::system(),
                _ => {}
            }
        }
        let wind = (held[1] as i32 - held[0] as i32, held[3] as i32 - held[2] as i32);
        for ball in &mut balls[..count] {
            ball.dx = (ball.dx + wind.0 * WIND).clamp(-MAX_SPEED, MAX_SPEED);
            ball.dy += wind.1 * WIND * 2;
            step(ball, size(&window));
        }
        draw(&mut window, &balls[..count], fps, wind, &colors);
        window.present();

        frames += 1;
        let now = genesis::uptime_ms();
        if now - second_started >= 1000 {
            (fps, frames, second_started) = (frames, 0, now);
        }
        genesis::sleep(FRAME_MS);
    }
}

/// Adds a ball at `at`, or anywhere, in a window `width` by `height`.
fn add_ball(balls: &mut [Ball; MAX_BALLS], count: &mut usize, random: &mut Random, at: Option<(i32, i32)>, (width, height): (i32, i32)) {
    let radius = 10 + random.next(16);
    let room = (width - 2 * radius).max(1) as u32;
    let (x, y) = at.unwrap_or((radius + random.next(room), radius + random.next(120)));
    let ball = Ball {
        x: x.clamp(radius, (width - radius).max(radius)) * SCALE,
        y: y.clamp(radius, (height - radius).max(radius)) * SCALE,
        dx: (random.next(97) + 24) * if random.next(2) == 0 { 1 } else { -1 },
        dy: -random.next(80),
        radius,
        color: COLORS[random.next(COLORS.len() as u32) as usize],
    };
    // When full, the oldest ball makes way.
    if *count == MAX_BALLS {
        balls.rotate_left(1);
        *count -= 1;
    }
    balls[*count] = ball;
    *count += 1;
}

/// Moves a ball one frame on, bouncing it off the walls of a window `width`
/// by `height` without losing speed.
fn step(ball: &mut Ball, (width, height): (i32, i32)) {
    ball.dy += GRAVITY;
    ball.x += ball.dx;
    ball.y += ball.dy;
    let low = ball.radius * SCALE;
    let (high_x, high_y) = (((width - ball.radius) * SCALE).max(low), ((height - ball.radius) * SCALE).max(low));
    if ball.x < low || ball.x > high_x {
        ball.dx = -ball.dx;
        ball.x = ball.x.clamp(low, high_x);
    }
    if ball.y > high_y {
        // Undo this frame's pull, so each bounce reaches the same height.
        ball.dy = -(ball.dy - GRAVITY);
        ball.y = high_y;
    } else if ball.y < low {
        ball.dy = -ball.dy;
        ball.y = low;
    }
}

fn draw(window: &mut Window, balls: &[Ball], fps: u32, wind: (i32, i32), colors: &Palette) {
    let (width, height) = (window.width() as i32, window.height() as i32);
    window.fill_rect(0, 0, width, height, colors.layer);
    for ball in balls {
        let (x, y, r) = (ball.x / SCALE, ball.y / SCALE, ball.radius);
        window.fill_circle(x, y, r, ball.color);
        // A highlight, up and to the left.
        window.fill_circle(x - r / 3, y - r / 3, r / 3, ball.color.mix(Color::WHITE, 120));
    }
    let mut text = Text { bytes: [0; 64], len: 0 };
    let plural = if balls.len() == 1 { "" } else { "s" };
    let _ = write!(text, "{} ball{plural}, {fps} frames a second", balls.len());
    let arrows = [(wind.0 < 0, " ←"), (wind.0 > 0, " →"), (wind.1 < 0, " ↑"), (wind.1 > 0, " ↓")];
    if wind != (0, 0) {
        let _ = write!(text, "; blowing");
        for (_, arrow) in arrows.iter().filter(|(on, _)| *on) {
            let _ = write!(text, "{arrow}");
        }
    }
    let line = core::str::from_utf8(&text.bytes[..text.len]).unwrap_or("");
    window.draw_text(12, 10, line, colors.text);
    window.draw_text(12, height - 26, "Click or Space adds a ball; C clears; hold arrows to blow.", colors.text_secondary);
}
