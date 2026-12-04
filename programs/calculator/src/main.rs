//! Calculator: adds, subtracts, multiplies and divides, with the mouse or
//! the keyboard (digits, . + - * / %, Enter or = for the answer, Backspace,
//! and Esc to clear). Pressing = again repeats the last step.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};

use genesis::gui::{ellipsize, fonts, keys};
use genesis::ui::{Rect, Style, Ui};
use genesis::{Event, Window};

genesis::entry!(main);

const WIDTH: usize = 340;
const HEIGHT: usize = 500;
const MARGIN: i32 = 14;
const GAP: i32 = 8;
const DISPLAY: i32 = 132;
/// Digits an entry can have.
const MAX_DIGITS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Add,
    Subtract,
    Multiply,
    Divide,
}

impl Op {
    fn symbol(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Subtract => "−",
            Op::Multiply => "×",
            Op::Divide => "÷",
        }
    }

    fn apply(self, a: f64, b: f64) -> Option<f64> {
        let result = match self {
            Op::Add => a + b,
            Op::Subtract => a - b,
            Op::Multiply => a * b,
            Op::Divide if b == 0.0 => return None,
            Op::Divide => a / b,
        };
        result.is_finite().then_some(result)
    }
}

/// A key on the keypad.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Digit(u8),
    Point,
    Op(Op),
    Equals,
    Clear,
    Back,
    Percent,
    Negate,
}

/// The keypad, row by row.
const KEYPAD: [[Button; 4]; 5] = [
    [Button::Clear, Button::Back, Button::Percent, Button::Op(Op::Divide)],
    [Button::Digit(b'7'), Button::Digit(b'8'), Button::Digit(b'9'), Button::Op(Op::Multiply)],
    [Button::Digit(b'4'), Button::Digit(b'5'), Button::Digit(b'6'), Button::Op(Op::Subtract)],
    [Button::Digit(b'1'), Button::Digit(b'2'), Button::Digit(b'3'), Button::Op(Op::Add)],
    [Button::Negate, Button::Digit(b'0'), Button::Point, Button::Equals],
];

impl Button {
    fn label(self) -> String {
        match self {
            Button::Digit(d) => (d as char).to_string(),
            Button::Point => String::from("."),
            Button::Op(op) => String::from(op.symbol()),
            Button::Equals => String::from("="),
            Button::Clear => String::from("C"),
            Button::Back => String::from("←"),
            Button::Percent => String::from("%"),
            Button::Negate => String::from("±"),
        }
    }
}

#[derive(Default)]
struct Calculator {
    /// What's being typed (or the last answer), as text.
    entry: String,
    /// The number before the operator, and the operator, once one is pressed.
    left: Option<f64>,
    pending: Option<Op>,
    /// The next digit starts a new number.
    fresh: bool,
    /// The last step, for pressing = again.
    last: Option<(Op, f64)>,
    /// The sum so far, shown above the entry ("12 + 7 =").
    history: String,
    /// Something went wrong ("Can't divide by zero"); the next key clears it.
    problem: Option<&'static str>,
}

fn main() {
    let window = match Window::new("Calculator", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("calculator: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    let mut ui = Ui::new(window);
    let mut calc = Calculator { entry: String::from("0"), fresh: true, ..Calculator::default() };
    draw(&mut ui, &mut calc);
    loop {
        match ui.next_event() {
            Event::Close => break,
            Event::Key(key) => {
                let button = match key.code {
                    d @ b'0'..=b'9' => Some(Button::Digit(d)),
                    b'.' | b',' => Some(Button::Point),
                    b'+' => Some(Button::Op(Op::Add)),
                    b'-' => Some(Button::Op(Op::Subtract)),
                    b'*' | b'x' | b'X' => Some(Button::Op(Op::Multiply)),
                    b'/' => Some(Button::Op(Op::Divide)),
                    b'=' | keys::ENTER => Some(Button::Equals),
                    b'%' => Some(Button::Percent),
                    keys::BACKSPACE => Some(Button::Back),
                    keys::ESCAPE | b'c' | b'C' => Some(Button::Clear),
                    _ => None,
                };
                if let Some(button) = button {
                    calc.press(button);
                }
            }
            _ => {}
        }
        draw(&mut ui, &mut calc);
    }
}

/// A number as the display shows it: up to 10 decimal places, without
/// trailing zeros; very big or small numbers in scientific notation.
fn show(value: f64) -> String {
    if value == 0.0 {
        return String::from("0");
    }
    let magnitude = if value < 0.0 { -value } else { value };
    if !(1e-10..1e16).contains(&magnitude) {
        let text = format!("{value:e}");
        // Keep about 10 significant digits.
        return match text.split_once('e') {
            Some((mantissa, exponent)) => format!("{}e{exponent}", &mantissa[..mantissa.len().min(12)]),
            None => text,
        };
    }
    let text = format!("{value:.10}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { String::from("0") } else { text.to_string() }
}

impl Calculator {
    fn value(&self) -> f64 {
        self.entry.parse().unwrap_or(0.0)
    }

    fn set_value(&mut self, value: f64) {
        self.entry = show(value);
    }

    fn press(&mut self, button: Button) {
        if self.problem.take().is_some() {
            *self = Calculator { entry: String::from("0"), fresh: true, ..Calculator::default() };
            if !matches!(button, Button::Digit(_) | Button::Point) {
                return;
            }
        }
        match button {
            Button::Digit(digit) => {
                if self.fresh {
                    (self.entry, self.fresh) = (String::new(), false);
                    if self.pending.is_none() {
                        self.history.clear();
                    }
                }
                let digits = self.entry.chars().filter(char::is_ascii_digit).count();
                if self.entry == "0" {
                    self.entry.clear();
                } else if self.entry == "-0" {
                    self.entry = String::from("-");
                }
                if digits < MAX_DIGITS {
                    self.entry.push(digit as char);
                }
            }
            Button::Point => {
                if self.fresh {
                    (self.entry, self.fresh) = (String::from("0"), false);
                }
                if !self.entry.contains('.') {
                    self.entry.push('.');
                }
            }
            Button::Op(op) => {
                if let (Some(left), Some(pending), false) = (self.left, self.pending, self.fresh) {
                    // 12 + 7 × ...: work out 12 + 7 first.
                    match pending.apply(left, self.value()) {
                        Some(result) => self.set_value(result),
                        None => return self.fail(pending),
                    }
                }
                self.left = Some(self.value());
                self.pending = Some(op);
                self.fresh = true;
                self.history = format!("{} {}", self.entry, op.symbol());
            }
            Button::Equals => {
                let (op, right, left) = match (self.pending, self.left) {
                    (Some(op), Some(left)) => (op, self.value(), left),
                    // = again repeats the last step on the answer.
                    _ => match self.last {
                        Some((op, right)) => (op, right, self.value()),
                        None => return,
                    },
                };
                match op.apply(left, right) {
                    Some(result) => {
                        self.history = format!("{} {} {} =", show(left), op.symbol(), show(right));
                        self.set_value(result);
                        (self.last, self.left, self.pending, self.fresh) = (Some((op, right)), None, None, true);
                    }
                    None => self.fail(op),
                }
            }
            Button::Clear => *self = Calculator { entry: String::from("0"), fresh: true, ..Calculator::default() },
            Button::Back => {
                if !self.fresh {
                    self.entry.pop();
                    if self.entry.is_empty() || self.entry == "-" {
                        self.entry = String::from("0");
                    }
                }
            }
            Button::Percent => {
                // 200 + 10% is 200 + 20; 200 × 10% is 200 × 0.1.
                let percent = match (self.left, self.pending) {
                    (Some(left), Some(Op::Add | Op::Subtract)) => left * self.value() / 100.0,
                    _ => self.value() / 100.0,
                };
                self.set_value(percent);
                self.fresh = true;
            }
            Button::Negate => {
                if self.entry.starts_with('-') {
                    self.entry.remove(0);
                } else if self.entry != "0" {
                    self.entry.insert(0, '-');
                }
            }
        }
    }

    fn fail(&mut self, op: Op) {
        self.problem = Some(if op == Op::Divide { "Can't divide by zero" } else { "That's too big" });
        (self.left, self.pending, self.last, self.fresh) = (None, None, None, true);
        self.history.clear();
    }
}

fn draw(ui: &mut Ui, calc: &mut Calculator) {
    let p = ui.palette();
    ui.clear(p.layer);
    let width = ui.width();

    // The display: the sum so far, small, and the number, as big as fits.
    let right = width - MARGIN - 6;
    let history = ellipsize(&fonts::BODY, &calc.history, (width - 2 * MARGIN - 12) as usize);
    ui.text(right - fonts::BODY.width(&history) as i32, 26, &history, &fonts::BODY, p.text_secondary);
    let shown = calc.problem.map_or_else(|| calc.entry.clone(), String::from);
    let room = (width - 2 * MARGIN - 12) as usize;
    let face = [&fonts::DISPLAY, &fonts::TITLE, &fonts::SUBTITLE].into_iter().find(|f| f.width(&shown) <= room).unwrap_or(&fonts::SUBTITLE);
    let shown = ellipsize(face, &shown, room);
    let top = DISPLAY - 18 - face.line_height as i32;
    ui.text(right - face.width(&shown) as i32, top, &shown, face, p.text);

    // The keypad.
    let key_width = (width - 2 * MARGIN - 3 * GAP) / 4;
    let key_height = (ui.height() - DISPLAY - MARGIN - 4 * GAP) / 5;
    let mut pressed = None;
    for (row, buttons) in KEYPAD.iter().enumerate() {
        for (col, &button) in buttons.iter().enumerate() {
            let rect = Rect::new(MARGIN + col as i32 * (key_width + GAP), DISPLAY + row as i32 * (key_height + GAP), key_width, key_height);
            let pending = matches!(button, Button::Op(op) if calc.pending == Some(op) && calc.fresh);
            let style = match button {
                Button::Equals => Style::Primary,
                _ if pending => Style::Primary,
                Button::Digit(_) | Button::Point | Button::Negate => Style::Normal,
                _ => Style::Quiet,
            };
            let id = (row * 4 + col) as u32 + 1;
            if style == Style::Quiet {
                // Operators sit on a faint card even when not hovered.
                ui.window().fill_round_rect(rect.x, rect.y, rect.w, rect.h, 8, p.card.mix(p.layer, 110));
            }
            if ui.button(id, rect, "", style) {
                pressed = Some(button);
            }
            let label = button.label();
            let color = match button {
                _ if style == Style::Primary => p.on_accent,
                Button::Op(_) | Button::Percent | Button::Clear | Button::Back => p.accent,
                _ => p.text,
            };
            let face = &fonts::SUBTITLE;
            let x = rect.x + (rect.w - face.width(&label) as i32) / 2;
            ui.text(x, face.centered_top(rect.y, rect.h), &label, face, color);
        }
    }
    ui.present();
    if let Some(button) = pressed {
        calc.press(button);
        draw(ui, calc);
    }
}