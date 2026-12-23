//! CFF outlines: the `CFF ` table of OpenType fonts with PostScript
//! (cubic) outlines, such as Noto Sans CJK. Glyphs are Type 2 charstrings,
//! a small stack language with subroutines; hints are read and ignored.
//! CID-keyed fonts (with an FDArray per group of glyphs) are handled.
//! (CFF2, the variable form, is not yet.)

use crate::data::Data;
use crate::font::Font;
use crate::outline::Sink;
use crate::var::Coords;

const MAX_STACK: usize = 48;
const MAX_DEPTH: u32 = 10;

/// An INDEX: count, offset size, offsets, data.
#[derive(Clone, Copy, Default)]
struct Index<'a> {
    data: Data<'a>,
    count: usize,
    off_size: usize,
    base: usize,
}

impl<'a> Index<'a> {
    /// Reads the INDEX at `at`; returns it and the position after it.
    fn read(d: Data<'a>, at: usize) -> (Index<'a>, usize) {
        let count = d.u16(at) as usize;
        if count == 0 {
            return (Index::default(), at + 2);
        }
        let off_size = d.u8(at + 2) as usize;
        let base = at + 3 + (count + 1) * off_size - 1;
        let idx = Index { data: d, count, off_size, base };
        let end = base + idx.offset(count);
        (idx, end)
    }

    fn offset(&self, i: usize) -> usize {
        let at = self.base + 1 - (self.count + 1) * self.off_size + i * self.off_size;
        let mut v = 0usize;
        for k in 0..self.off_size {
            v = v << 8 | self.data.u8(at + k) as usize;
        }
        v
    }

    fn get(&self, i: usize) -> Data<'a> {
        if i >= self.count {
            return Data::default();
        }
        let (s, e) = (self.offset(i), self.offset(i + 1));
        if e < s {
            return Data::default();
        }
        self.data.range(self.base + s, e - s)
    }
}

/// Reads a DICT, calling `f(operator, operands)` for each entry
/// (two-byte operators are 1200 + the second byte).
fn dict(d: Data, mut f: impl FnMut(u16, &[i32])) {
    let mut ops = [0i32; MAX_STACK];
    let mut n = 0;
    let mut at = 0;
    while at < d.len() {
        let b = d.u8(at);
        match b {
            0..=21 => {
                let op = if b == 12 {
                    at += 1;
                    1200 + d.u8(at) as u16
                } else {
                    b as u16
                };
                at += 1;
                f(op, &ops[..n]);
                n = 0;
            }
            28 => {
                push(&mut ops, &mut n, d.i16(at + 1) as i32);
                at += 3;
            }
            29 => {
                push(&mut ops, &mut n, d.i32(at + 1));
                at += 5;
            }
            30 => {
                // A real number: skip its nibbles (only offsets matter here).
                at += 1;
                while at < d.len() {
                    let v = d.u8(at);
                    at += 1;
                    if v & 0x0F == 0x0F || v >> 4 == 0x0F {
                        break;
                    }
                }
                push(&mut ops, &mut n, 0);
            }
            32..=246 => {
                push(&mut ops, &mut n, b as i32 - 139);
                at += 1;
            }
            247..=250 => {
                push(&mut ops, &mut n, (b as i32 - 247) * 256 + d.u8(at + 1) as i32 + 108);
                at += 2;
            }
            251..=254 => {
                push(&mut ops, &mut n, -(b as i32 - 251) * 256 - d.u8(at + 1) as i32 - 108);
                at += 2;
            }
            _ => at += 1,
        }
    }
}

fn push(ops: &mut [i32; MAX_STACK], n: &mut usize, v: i32) {
    if *n < MAX_STACK {
        ops[*n] = v;
        *n += 1;
    }
}

fn bias(count: usize) -> i32 {
    if count < 1240 {
        107
    } else if count < 33900 {
        1131
    } else {
        32768
    }
}

/// What's needed to run one glyph's charstring.
struct Context<'a> {
    global: Index<'a>,
    local: Index<'a>,
}

fn private_subrs<'a>(cff: Data<'a>, private: (usize, usize)) -> Index<'a> {
    let (size, offset) = private;
    let p = cff.range(offset, size);
    let mut subrs = 0usize;
    dict(p, |op, args| {
        if op == 19 && !args.is_empty() {
            subrs = args[0] as usize;
        }
    });
    if subrs == 0 {
        return Index::default();
    }
    Index::read(cff, offset + subrs).0
}

pub fn outline(font: &Font, glyph: u16, _coords: &Coords, sink: &mut dyn Sink) {
    let cff = font.cff();
    if cff.len() < 4 {
        return;
    }
    let header = cff.u8(2) as usize;
    let (_names, at) = Index::read(cff, header);
    let (tops, at) = Index::read(cff, at);
    let (_strings, at) = Index::read(cff, at);
    let (global, _) = Index::read(cff, at);
    let top = tops.get(0);
    let (mut charstrings, mut private, mut fd_array, mut fd_select) = (0usize, (0usize, 0usize), 0usize, 0usize);
    dict(top, |op, args| match (op, args.len()) {
        (17, 1..) => charstrings = args[0] as usize,
        (18, 2..) => private = (args[0] as usize, args[1] as usize),
        (1236, 1..) => fd_array = args[0] as usize,
        (1237, 1..) => fd_select = args[0] as usize,
        _ => {}
    });
    if charstrings == 0 {
        return;
    }
    let (strings, _) = Index::read(cff, charstrings);
    let code = strings.get(glyph as usize);
    if code.is_empty() {
        return;
    }
    let local = if fd_array != 0 && fd_select != 0 {
        let fd = fd_index(cff.from(fd_select), glyph, strings.count);
        let (fds, _) = Index::read(cff, fd_array);
        let mut p = (0usize, 0usize);
        dict(fds.get(fd as usize), |op, args| {
            if op == 18 && args.len() >= 2 {
                p = (args[0] as usize, args[1] as usize);
            }
        });
        private_subrs(cff, p)
    } else {
        private_subrs(cff, private)
    };
    let ctx = Context { global, local };
    let mut m = Machine { sink: &mut *sink, stack: [0; MAX_STACK], n: 0, x: 0, y: 0, stems: 0, open: false, width_done: false, done: false, seac: None };
    m.run(&ctx, code, 0);
    if m.open {
        m.sink.close();
    }
    // An accented character made of two others (endchar's old seac form):
    // the base, and the accent moved by (adx, ady).
    let Some([adx, ady, base, accent]) = m.seac else { return };
    let mut charset = 0usize;
    dict(top, |op, args| {
        if op == 15 && !args.is_empty() {
            charset = args[0] as usize;
        }
    });
    for (code, x, y) in [(base, 0, 0), (accent, adx, ady)] {
        let sid = STANDARD_SIDS[((code >> 16) & 255) as usize] as usize;
        let Some(glyph) = glyph_for_sid(cff, charset, strings.count, sid) else { continue };
        let mut m = Machine { sink: &mut *sink, stack: [0; MAX_STACK], n: 0, x, y, stems: 0, open: false, width_done: true, done: false, seac: None };
        m.run(&ctx, strings.get(glyph), 0);
        if m.open {
            m.sink.close();
        }
    }
}

/// StandardEncoding's glyphs as CFF string IDs, by code (for seac).
static STANDARD_SIDS: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
    23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71,
    72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 0, 111, 112, 113, 114, 0, 115, 116, 117, 118, 119, 120, 121, 122, 0, 123, 0, 124, 125, 126, 127, 128, 129, 130, 131,
    0, 132, 133, 0, 134, 135, 136, 137, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 138, 0, 139, 0, 0, 0, 0, 140, 141, 142, 143, 0, 0, 0, 0, 0, 144, 0, 0, 0, 145, 0, 0, 146, 147, 148, 149, 0,
    0, 0, 0,
];

/// The glyph a string ID names, through the font's charset.
fn glyph_for_sid(cff: Data, charset: usize, count: usize, sid: usize) -> Option<usize> {
    if sid == 0 {
        return None;
    }
    match charset {
        0 => return (sid < count).then_some(sid),
        1 | 2 => return None,
        _ => {}
    }
    let format = cff.u8(charset);
    let mut at = charset + 1;
    let mut glyph = 1;
    while glyph < count {
        if format == 0 {
            if cff.u16(at) as usize == sid {
                return Some(glyph);
            }
            at += 2;
            glyph += 1;
        } else {
            let first = cff.u16(at) as usize;
            let left = if format == 1 { cff.u8(at + 2) as usize } else { cff.u16(at + 2) as usize };
            at += if format == 1 { 3 } else { 4 };
            if sid >= first && sid <= first + left {
                return Some(glyph + sid - first);
            }
            glyph += left + 1;
            if format > 2 {
                return None;
            }
        }
    }
    None
}

fn fd_index(s: Data, glyph: u16, count: usize) -> u8 {
    match s.u8(0) {
        0 => s.u8(1 + glyph as usize),
        3 => {
            let ranges = s.u16(1) as usize;
            let g = glyph as usize;
            for r in 0..ranges {
                let first = s.u16(3 + r * 3) as usize;
                let next = if r + 1 < ranges { s.u16(3 + (r + 1) * 3) as usize } else { s.u16(3 + ranges * 3) as usize };
                if g >= first && g < next {
                    return s.u8(5 + r * 3);
                }
            }
            let _ = count;
            0
        }
        _ => 0,
    }
}

/// The charstring machine. Numbers are 16.16 fixed point.
struct Machine<'s> {
    sink: &'s mut dyn Sink,
    stack: [i32; MAX_STACK],
    n: usize,
    x: i32,
    y: i32,
    stems: usize,
    open: bool,
    width_done: bool,
    done: bool,
    /// endchar's accented-character form: adx, ady, base and accent codes.
    seac: Option<[i32; 4]>,
}

/// 16.16 to the outline's 1/64 font units.
fn to64(v: i32) -> i32 {
    v >> 10
}

impl Machine<'_> {
    fn push(&mut self, v: i32) {
        if self.n < MAX_STACK {
            self.stack[self.n] = v;
            self.n += 1;
        }
    }

    /// The first stack-clearing operator may carry the glyph's width
    /// first; drop it if the count says so.
    fn take_width(&mut self) {
        if !self.width_done {
            self.width_done = true;
            if self.n % 2 == 1 {
                self.stack.copy_within(1..self.n, 0);
                self.n -= 1;
            }
        }
    }

    fn move_to(&mut self, dx: i32, dy: i32) {
        if self.open {
            self.sink.close();
        }
        self.x = self.x.wrapping_add(dx);
        self.y = self.y.wrapping_add(dy);
        self.sink.move_to(to64(self.x), to64(self.y));
        self.open = true;
    }

    fn line_to(&mut self, dx: i32, dy: i32) {
        self.x = self.x.wrapping_add(dx);
        self.y = self.y.wrapping_add(dy);
        self.sink.line_to(to64(self.x), to64(self.y));
    }

    fn curve_to(&mut self, d: [i32; 6]) {
        let (x1, y1) = (self.x.wrapping_add(d[0]), self.y.wrapping_add(d[1]));
        let (x2, y2) = (x1.wrapping_add(d[2]), y1.wrapping_add(d[3]));
        self.x = x2.wrapping_add(d[4]);
        self.y = y2.wrapping_add(d[5]);
        self.sink.curve_to(to64(x1), to64(y1), to64(x2), to64(y2), to64(self.x), to64(self.y));
    }

    fn run(&mut self, ctx: &Context, code: Data, depth: u32) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut at = 0;
        while at < code.len() && !self.done {
            let b = code.u8(at);
            at += 1;
            match b {
                32..=246 => self.push((b as i32 - 139) << 16),
                247..=250 => {
                    self.push(((b as i32 - 247) * 256 + code.u8(at) as i32 + 108) << 16);
                    at += 1;
                }
                251..=254 => {
                    self.push((-(b as i32 - 251) * 256 - code.u8(at) as i32 - 108) << 16);
                    at += 1;
                }
                28 => {
                    self.push((code.i16(at) as i32) << 16);
                    at += 2;
                }
                255 => {
                    self.push(code.i32(at));
                    at += 4;
                }
                1 | 3 | 18 | 23 => {
                    // Stems.
                    self.take_width();
                    self.stems += self.n / 2;
                    self.n = 0;
                }
                19 | 20 => {
                    // hintmask, cntrmask: implicit vstems, then the mask bytes.
                    self.take_width();
                    self.stems += self.n / 2;
                    self.n = 0;
                    at += self.stems.div_ceil(8);
                }
                21 => {
                    self.take_width();
                    if self.n >= 2 {
                        let (dx, dy) = (self.stack[self.n - 2], self.stack[self.n - 1]);
                        self.move_to(dx, dy);
                    }
                    self.n = 0;
                }
                22 | 4 => {
                    if !self.width_done {
                        self.width_done = true;
                        if self.n == 2 {
                            self.stack[0] = self.stack[1];
                            self.n = 1;
                        }
                    }
                    if self.n >= 1 {
                        let v = self.stack[self.n - 1];
                        if b == 22 { self.move_to(v, 0) } else { self.move_to(0, v) }
                    }
                    self.n = 0;
                }
                5 => {
                    let mut i = 0;
                    while i + 1 < self.n {
                        self.line_to(self.stack[i], self.stack[i + 1]);
                        i += 2;
                    }
                    self.n = 0;
                }
                6 | 7 => {
                    let mut horizontal = b == 6;
                    for i in 0..self.n {
                        let v = self.stack[i];
                        if horizontal { self.line_to(v, 0) } else { self.line_to(0, v) }
                        horizontal = !horizontal;
                    }
                    self.n = 0;
                }
                8 => {
                    let mut i = 0;
                    while i + 5 < self.n {
                        let s = &self.stack;
                        let d = [s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]];
                        self.curve_to(d);
                        i += 6;
                    }
                    self.n = 0;
                }
                24 => {
                    // rcurveline: curves, then a line.
                    let mut i = 0;
                    while i + 7 < self.n {
                        let s = &self.stack;
                        let d = [s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]];
                        self.curve_to(d);
                        i += 6;
                    }
                    if i + 1 < self.n {
                        self.line_to(self.stack[i], self.stack[i + 1]);
                    }
                    self.n = 0;
                }
                25 => {
                    // rlinecurve: lines, then a curve.
                    let mut i = 0;
                    while i + 6 < self.n {
                        self.line_to(self.stack[i], self.stack[i + 1]);
                        i += 2;
                    }
                    if i + 5 < self.n {
                        let s = &self.stack;
                        let d = [s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]];
                        self.curve_to(d);
                    }
                    self.n = 0;
                }
                26 | 27 => {
                    // vvcurveto, hhcurveto.
                    let mut i = 0;
                    let mut first = 0;
                    if self.n % 4 == 1 {
                        first = self.stack[0];
                        i = 1;
                    }
                    while i + 3 < self.n {
                        let s = &self.stack;
                        let d = if b == 26 {
                            [first, s[i], s[i + 1], s[i + 2], 0, s[i + 3]]
                        } else {
                            [s[i], first, s[i + 1], s[i + 2], s[i + 3], 0]
                        };
                        self.curve_to(d);
                        first = 0;
                        i += 4;
                    }
                    self.n = 0;
                }
                30 | 31 => {
                    // vhcurveto, hvcurveto: alternating.
                    let mut horizontal = b == 31;
                    let mut i = 0;
                    while i + 3 < self.n {
                        let s = &self.stack;
                        let last = if i + 5 == self.n { s[i + 4] } else { 0 };
                        let d = if horizontal {
                            [s[i], 0, s[i + 1], s[i + 2], last, s[i + 3]]
                        } else {
                            [0, s[i], s[i + 1], s[i + 2], s[i + 3], last]
                        };
                        self.curve_to(d);
                        horizontal = !horizontal;
                        i += 4;
                    }
                    self.n = 0;
                }
                10 | 29 => {
                    if self.n == 0 {
                        return;
                    }
                    self.n -= 1;
                    let which = (self.stack[self.n] >> 16) as i32;
                    let index = if b == 10 { ctx.local } else { ctx.global };
                    let i = which + bias(index.count);
                    if i >= 0 {
                        let sub = index.get(i as usize);
                        self.run(ctx, sub, depth + 1);
                    }
                }
                11 => return,
                14 => {
                    // endchar, perhaps in its old accented-character form.
                    self.take_width();
                    if self.n == 4 {
                        let s = self.stack;
                        self.seac = Some([s[0], s[1], s[2], s[3]]);
                    }
                    self.n = 0;
                    self.done = true;
                }
                12 => {
                    let op = code.u8(at);
                    at += 1;
                    let s = self.stack;
                    match op {
                        35 if self.n >= 13 => {
                            // flex
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], s[5]]);
                            self.curve_to([s[6], s[7], s[8], s[9], s[10], s[11]]);
                        }
                        34 if self.n >= 7 => {
                            // hflex: two curves, level at both ends.
                            self.curve_to([s[0], 0, s[1], s[2], s[3], 0]);
                            self.curve_to([s[4], 0, s[5], s[2].wrapping_neg(), s[6], 0]);
                        }
                        36 if self.n >= 9 => {
                            // hflex1: ends back at the starting height.
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], 0]);
                            let dy = s[1].wrapping_add(s[3]).wrapping_add(s[7]);
                            self.curve_to([s[5], 0, s[6], s[7], s[8], dy.wrapping_neg()]);
                        }
                        37 if self.n >= 11 => {
                            // flex1
                            let (x0, y0) = (self.x, self.y);
                            let dx: i32 = (0..5).map(|k| s[2 * k]).fold(0i32, |a, v| a.wrapping_add(v));
                            let dy: i32 = (0..5).map(|k| s[2 * k + 1]).fold(0i32, |a, v| a.wrapping_add(v));
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], s[5]]);
                            let (lx, ly) = if dx.unsigned_abs() > dy.unsigned_abs() {
                                (s[10], y0.wrapping_sub(self.y).wrapping_sub(s[7]).wrapping_sub(s[9]))
                            } else {
                                (x0.wrapping_sub(self.x).wrapping_sub(s[6]).wrapping_sub(s[8]), s[10])
                            };
                            self.curve_to([s[6], s[7], s[8], s[9], lx, ly]);
                        }
                        _ => {}
                    }
                    self.n = 0;
                }
                _ => self.n = 0,
            }
        }
    }
}
