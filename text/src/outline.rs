//! Glyph outlines: what the font readers produce and the rasterizer
//! consumes.

use alloc::vec::Vec;

/// Receives an outline's contours. Coordinates are in 1/64ths of a font
/// unit, y up.
pub trait Sink {
    fn move_to(&mut self, x: i32, y: i32);
    fn line_to(&mut self, x: i32, y: i32);
    fn quad_to(&mut self, x1: i32, y1: i32, x: i32, y: i32);
    fn curve_to(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x: i32, y: i32);
    fn close(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Move(i32, i32),
    Line(i32, i32),
    Quad(i32, i32, i32, i32),
    Curve(i32, i32, i32, i32, i32, i32),
    Close,
}

/// An outline kept as a list of commands.
#[derive(Clone, Debug, Default)]
pub struct Path {
    pub cmds: Vec<Cmd>,
}

impl Path {
    /// The box around every point, on-curve or not: (x_min, y_min,
    /// x_max, y_max), or `None` for an empty outline.
    pub fn control_box(&self) -> Option<(i32, i32, i32, i32)> {
        let mut b: Option<(i32, i32, i32, i32)> = None;
        let mut add = |x: i32, y: i32| {
            b = Some(match b {
                None => (x, y, x, y),
                Some((a, c, d, e)) => (a.min(x), c.min(y), d.max(x), e.max(y)),
            });
        };
        for cmd in &self.cmds {
            match *cmd {
                Cmd::Move(x, y) | Cmd::Line(x, y) => add(x, y),
                Cmd::Quad(x1, y1, x, y) => {
                    add(x1, y1);
                    add(x, y);
                }
                Cmd::Curve(x1, y1, x2, y2, x, y) => {
                    add(x1, y1);
                    add(x2, y2);
                    add(x, y);
                }
                Cmd::Close => {}
            }
        }
        b
    }
}

impl Sink for Path {
    fn move_to(&mut self, x: i32, y: i32) {
        self.cmds.push(Cmd::Move(x, y));
    }
    fn line_to(&mut self, x: i32, y: i32) {
        self.cmds.push(Cmd::Line(x, y));
    }
    fn quad_to(&mut self, x1: i32, y1: i32, x: i32, y: i32) {
        self.cmds.push(Cmd::Quad(x1, y1, x, y));
    }
    fn curve_to(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x: i32, y: i32) {
        self.cmds.push(Cmd::Curve(x1, y1, x2, y2, x, y));
    }
    fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
}
