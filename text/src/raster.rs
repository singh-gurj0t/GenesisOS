//! Turns outlines into anti-aliased coverage: for each pixel, exactly how
//! much of it the glyph covers (0 to 255).
//!
//! The method is the one FreeType's "smooth" rasterizer uses. Each edge
//! leaves two numbers in every pixel cell it crosses: `cover`, how far it
//! runs down through the cell (signed: down one way round, up the other),
//! and `area`, that times where it crosses (so the part of the cell to its
//! right can be worked out). Sweeping each row from the left, the running
//! sum of `cover` says how much of the pixel lies inside the outline, and
//! `area` corrects it for the edges inside the pixel itself. Curves are
//! cut into short straight lines first. All in integers: positions in
//! 1/256ths of a pixel.

use alloc::vec::Vec;

use crate::outline::{Cmd, Path};

/// 1/256ths of a pixel per pixel.
const ONE: i32 = 256;

/// A glyph's picture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// From the pen position right to the bitmap's left edge, pixels.
    pub left: i32,
    /// From the baseline up to the bitmap's top edge, pixels.
    pub top: i32,
    /// Coverage, `width` bytes per row, top row first.
    pub data: Vec<u8>,
}

/// How outline coordinates (1/64 font units, y up) become pixels.
#[derive(Clone, Copy, Debug)]
pub struct Scale {
    /// Pixels per em, in 1/64ths.
    pub size: u32,
    pub units_per_em: u16,
    /// Added to x, in 1/256ths of a pixel (for sub-pixel positions).
    pub x_offset: i32,
    /// Slant: x moves this much per unit of y (16.16), for a synthetic
    /// oblique.
    pub shear: i32,
}

impl Scale {
    /// (x, y) in 1/256 pixel, y still up.
    #[inline]
    fn apply(&self, x: i32, y: i32) -> (i32, i32) {
        let den = 16 * self.units_per_em as i64;
        let s = self.size as i64;
        let round = |v: i64| if v >= 0 { (v + den / 2) / den } else { -((-v + den / 2) / den) };
        let py = round(y as i64 * s);
        let mut px = round(x as i64 * s) + self.x_offset as i64;
        if self.shear != 0 {
            px += (py * self.shear as i64) >> 16;
        }
        (px as i32, py as i32)
    }
}

/// Keeps its buffers between glyphs.
#[derive(Default)]
pub struct Rasterizer {
    /// Cut curves far finer than the eye needs (within 1/1024 pixel rather
    /// than 1/16): for measuring the ordinary drawing's error.
    pub precise: bool,
    cover: Vec<i32>,
    area: Vec<i32>,
    width: i32,
    height: i32,
    /// Where the last line ended (1/256 px, y down, bitmap coordinates).
    pen: (i32, i32),
    start: (i32, i32),
}

impl Rasterizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Draws `path` at `scale`.
    pub fn render(&mut self, path: &Path, scale: &Scale) -> Bitmap {
        // Transform every point, and find the box around them.
        let mut pts: Vec<Cmd> = Vec::with_capacity(path.cmds.len());
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        let mut grow = |x: i32, y: i32| {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        };
        for cmd in &path.cmds {
            pts.push(match *cmd {
                Cmd::Move(x, y) => {
                    let p = scale.apply(x, y);
                    grow(p.0, p.1);
                    Cmd::Move(p.0, p.1)
                }
                Cmd::Line(x, y) => {
                    let p = scale.apply(x, y);
                    grow(p.0, p.1);
                    Cmd::Line(p.0, p.1)
                }
                Cmd::Quad(ax, ay, x, y) => {
                    let a = scale.apply(ax, ay);
                    let p = scale.apply(x, y);
                    grow(a.0, a.1);
                    grow(p.0, p.1);
                    Cmd::Quad(a.0, a.1, p.0, p.1)
                }
                Cmd::Curve(ax, ay, bx, by, x, y) => {
                    let a = scale.apply(ax, ay);
                    let b = scale.apply(bx, by);
                    let p = scale.apply(x, y);
                    grow(a.0, a.1);
                    grow(b.0, b.1);
                    grow(p.0, p.1);
                    Cmd::Curve(a.0, a.1, b.0, b.1, p.0, p.1)
                }
                Cmd::Close => Cmd::Close,
            });
        }
        if x0 > x1 {
            return Bitmap::default();
        }
        // Whole pixels around the outline (FreeType's way: floor and ceiling
        // of its control box).
        let left = x0.div_euclid(ONE);
        let right = (x1 + ONE - 1).div_euclid(ONE);
        let bottom = y0.div_euclid(ONE);
        let top = (y1 + ONE - 1).div_euclid(ONE);
        let (w, h) = ((right - left).max(0), (top - bottom).max(0));
        if w == 0 || h == 0 || (w as i64) * (h as i64) > 4 << 20 {
            return Bitmap { width: 0, height: 0, left, top, data: Vec::new() };
        }
        self.width = w;
        self.height = h;
        let cells = (w * h) as usize;
        self.cover.clear();
        self.cover.resize(cells, 0);
        self.area.clear();
        self.area.resize(cells, 0);
        // To bitmap coordinates: x from the left edge, y down from the top.
        let (ox, oy) = (left * ONE, top * ONE);
        let to = |x: i32, y: i32| (x - ox, oy - y);
        for cmd in pts {
            match cmd {
                Cmd::Move(x, y) => {
                    self.close();
                    let p = to(x, y);
                    self.pen = p;
                    self.start = p;
                }
                Cmd::Line(x, y) => {
                    let p = to(x, y);
                    self.line_to(p);
                }
                Cmd::Quad(ax, ay, x, y) => {
                    let (a, p) = (to(ax, ay), to(x, y));
                    self.quad_to(a, p);
                }
                Cmd::Curve(ax, ay, bx, by, x, y) => {
                    let (a, b, p) = (to(ax, ay), to(bx, by), to(x, y));
                    self.curve_to(a, b, p);
                }
                Cmd::Close => self.close(),
            }
        }
        self.close();
        let mut data = Vec::with_capacity(cells);
        for row in 0..h as usize {
            let mut acc: i32 = 0;
            for col in 0..w as usize {
                let i = row * w as usize + col;
                acc += self.cover[i];
                let a = acc * (2 * ONE) - self.area[i];
                let mut c = a >> 9;
                if c < 0 {
                    c = !c;
                }
                data.push(c.min(255) as u8);
            }
        }
        Bitmap { width: w as u32, height: h as u32, left, top, data }
    }

    fn close(&mut self) {
        if self.pen != self.start {
            let s = self.start;
            self.line_to(s);
        }
    }

    fn quad_to(&mut self, a: (i32, i32), p: (i32, i32)) {
        let p0 = self.pen;
        let dx = (p0.0 + p.0 - 2 * a.0).abs();
        let dy = (p0.1 + p.1 - 2 * a.1).abs();
        let mut d = dx.max(dy);
        // Each halving quarters the deviation. Stop when the second
        // difference is within 1/16 pixel: the lines are then within about
        // 1/45 pixel of the curve. (FreeType stops at 1/4, about 1/11 pixel
        // off, which shows as up to 30/255 in a pixel's coverage; this
        // keeps within 7/255.)
        let limit = if self.precise { 1 } else { ONE / 16 };
        let mut shift = 0;
        while d > limit && shift < 10 {
            d >>= 2;
            shift += 1;
        }
        let n = 1i64 << shift;
        let n2 = n * n;
        for i in 1..=n {
            let (t, u) = (i, n - i);
            let x = (u * u * p0.0 as i64 + 2 * t * u * a.0 as i64 + t * t * p.0 as i64 + n2 / 2).div_euclid(n2);
            let y = (u * u * p0.1 as i64 + 2 * t * u * a.1 as i64 + t * t * p.1 as i64 + n2 / 2).div_euclid(n2);
            self.line_to((x as i32, y as i32));
        }
    }

    fn curve_to(&mut self, a: (i32, i32), b: (i32, i32), p: (i32, i32)) {
        let p0 = self.pen;
        let d1 = (p0.0 - 2 * a.0 + b.0).abs().max((p0.1 - 2 * a.1 + b.1).abs());
        let d2 = (a.0 - 2 * b.0 + p.0).abs().max((a.1 - 2 * b.1 + p.1).abs());
        // A cubic strays up to 3/4 of its largest second difference.
        let mut d = d1.max(d2) * 3;
        let limit = if self.precise { 1 } else { ONE / 16 };
        let mut shift = 0;
        while d > limit && shift < 10 {
            d >>= 2;
            shift += 1;
        }
        let n = 1i64 << shift;
        let n3 = n * n * n;
        for i in 1..=n {
            let (t, u) = (i, n - i);
            let (c0, c1, c2, c3) = (u * u * u, 3 * u * u * t, 3 * u * t * t, t * t * t);
            let x = (c0 * p0.0 as i64 + c1 * a.0 as i64 + c2 * b.0 as i64 + c3 * p.0 as i64 + n3 / 2).div_euclid(n3);
            let y = (c0 * p0.1 as i64 + c1 * a.1 as i64 + c2 * b.1 as i64 + c3 * p.1 as i64 + n3 / 2).div_euclid(n3);
            self.line_to((x as i32, y as i32));
        }
    }

    fn line_to(&mut self, p: (i32, i32)) {
        let p0 = self.pen;
        self.pen = p;
        let (w, h) = (self.width * ONE, self.height * ONE);
        let clamp = |q: (i32, i32)| (q.0.clamp(0, w), q.1.clamp(0, h));
        let (a, b) = (clamp(p0), clamp(p));
        if a.1 == b.1 {
            return;
        }
        // Cut the line at each row boundary it crosses.
        let (x0, y0, x1, y1) = (a.0 as i64, a.1 as i64, b.0 as i64, b.1 as i64);
        let at_y = |y: i64| -> i32 {
            let num = (y - y0) * (x1 - x0);
            let den = y1 - y0;
            (x0 + div_round(num, den)) as i32
        };
        let down = y1 > y0;
        let mut y = a.1;
        let mut x = a.0;
        loop {
            // The next row boundary in the line's direction.
            let row = if down { y.div_euclid(ONE) } else { (y - 1).div_euclid(ONE) };
            let boundary = if down { (row + 1) * ONE } else { row * ONE };
            let (ny, nx) = if (down && boundary >= b.1) || (!down && boundary <= b.1) {
                (b.1, b.0)
            } else {
                (boundary, at_y(boundary as i64))
            };
            self.row_piece(row, x, y - row * ONE, nx, ny - row * ONE);
            if ny == b.1 {
                break;
            }
            x = nx;
            y = ny;
        }
    }

    /// A piece of a line within one row (y from 0 to ONE in the row).
    fn row_piece(&mut self, row: i32, xa: i32, ya: i32, xb: i32, yb: i32) {
        if row < 0 || row >= self.height || ya == yb {
            return;
        }
        let base = (row * self.width) as usize;
        let col_a = xa.div_euclid(ONE);
        let col_b = xb.div_euclid(ONE);
        if col_a == col_b || (xa == xb) {
            let col = col_a.min(self.width - 1);
            self.cell(base, col, xa - col * ONE, ya, xb - col * ONE, yb);
            return;
        }
        // Cut at each column boundary.
        let right = xb > xa;
        let (x0, y0, x1, y1) = (xa as i64, ya as i64, xb as i64, yb as i64);
        let at_x = |x: i64| -> i32 { (y0 + div_round((x - x0) * (y1 - y0), x1 - x0)) as i32 };
        let (mut x, mut y) = (xa, ya);
        loop {
            let col = if right { x.div_euclid(ONE) } else { (x - 1).div_euclid(ONE) };
            let boundary = if right { (col + 1) * ONE } else { col * ONE };
            let (nx, ny) = if (right && boundary >= xb) || (!right && boundary <= xb) {
                (xb, yb)
            } else {
                (boundary, at_x(boundary as i64))
            };
            if col >= 0 && col < self.width {
                self.cell(base, col, x - col * ONE, y, nx - col * ONE, ny);
            }
            if nx == xb {
                break;
            }
            x = nx;
            y = ny;
        }
    }

    #[inline]
    fn cell(&mut self, base: usize, col: i32, fxa: i32, ya: i32, fxb: i32, yb: i32) {
        if col < 0 {
            return;
        }
        let dy = yb - ya;
        let i = base + col as usize;
        self.cover[i] += dy;
        self.area[i] += dy * (fxa + fxb);
    }
}

fn div_round(num: i64, den: i64) -> i64 {
    if den == 0 {
        return 0;
    }
    let (n, d) = if den < 0 { (-num, -den) } else { (num, den) };
    if n >= 0 { (n + d / 2) / d } else { -((-n + d / 2) / d) }
}
