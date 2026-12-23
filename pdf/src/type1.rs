//! Type 1 fonts (Adobe Type 1 Font Format), as PDFs embed them (FontFile):
//! the clear-text part's encoding and matrix, then the eexec-encrypted
//! part's subroutines and charstrings, and an interpreter that draws them.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use genesis_text::outline::Sink;

use crate::encoding_tables::STANDARD_NAMES;

pub struct Type1 {
    /// Glyph names by index; index 0 is .notdef (or nothing).
    pub names: Vec<String>,
    by_name: BTreeMap<String, u16>,
    charstrings: Vec<Vec<u8>>,
    subrs: Vec<Vec<u8>>,
    /// The font's own encoding: each code's glyph (0: none).
    pub builtin: [u16; 256],
    pub units_per_em: f32,
}

/// Type 1's decryption (section 7): eexec uses 55665, charstrings 4330.
fn decrypt(data: &[u8], mut r: u16) -> Vec<u8> {
    data.iter()
        .map(|&c| {
            let p = c ^ (r >> 8) as u8;
            r = (c as u16).wrapping_add(r).wrapping_mul(52845).wrapping_add(22719);
            p
        })
        .collect()
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0 | 12)
}

/// Words in PostScript text, with a way to take raw bytes after one.
struct Words<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Words<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        while self.at < self.data.len() && is_space(self.data[self.at]) {
            self.at += 1;
        }
        let start = self.at;
        if start >= self.data.len() {
            return None;
        }
        // A name's slash, or a bracket, starts a word of its own.
        self.at += 1;
        if !matches!(self.data[start], b'[' | b']' | b'{' | b'}') {
            while self.at < self.data.len() && !is_space(self.data[self.at]) && !matches!(self.data[self.at], b'/' | b'[' | b']' | b'{' | b'}') {
                self.at += 1;
            }
        }
        Some(&self.data[start..self.at])
    }

    fn number(&mut self) -> Option<f32> {
        core::str::from_utf8(self.next()?).ok()?.parse().ok()
    }

    /// `len RD <len bytes>`: the bytes (after RD's one space).
    fn binary(&mut self) -> Option<&'a [u8]> {
        let len = self.number()? as usize;
        self.next()?;
        let start = self.at + 1;
        let bytes = self.data.get(start..start + len)?;
        self.at = start + len;
        Some(bytes)
    }
}

fn find(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).position(|w| w == what)
}

impl Type1 {
    /// Reads a font program: a PFB file, or PFA-like text with (binary or
    /// hex) eexec data. `length1` is the clear text's length, if known.
    pub fn parse(data: &[u8], length1: Option<usize>) -> Option<Type1> {
        // PFB: segments of clear text and binary.
        let joined;
        let mut length1 = length1;
        let data = if data.first() == Some(&0x80) {
            let mut out = Vec::new();
            let mut at = 0;
            while at + 6 <= data.len() && data[at] == 0x80 && data[at + 1] != 3 {
                let len = u32::from_le_bytes([data[at + 2], data[at + 3], data[at + 4], data[at + 5]]) as usize;
                let part = data.get(at + 6..at + 6 + len)?;
                if data[at + 1] == 1 && length1.is_none_or(|_| out.is_empty()) {
                    length1 = Some(len);
                }
                out.extend_from_slice(part);
                at += 6 + len;
            }
            joined = out;
            &joined[..]
        } else {
            data
        };
        // Where the encrypted part starts: after "eexec" and its white space.
        let clear_end = match length1 {
            Some(n) if n <= data.len() && find(&data[..n], b"eexec").is_some_and(|e| data[e + 5..n].iter().all(|&b| is_space(b))) => n,
            _ => {
                let mut at = find(data, b"eexec")? + 5;
                while at < data.len() && matches!(data[at], b'\r' | b'\n' | b' ' | b'\t') {
                    at += 1;
                }
                at
            }
        };
        let (clear, encrypted) = data.split_at(clear_end);
        // Hex eexec data, if its first four bytes are hex digits.
        let hex;
        let encrypted = if encrypted.len() >= 4 && encrypted[..4].iter().all(u8::is_ascii_hexdigit) {
            let digits: Vec<u8> = encrypted.iter().filter(|b| b.is_ascii_hexdigit()).map(|&b| (b as char).to_digit(16).unwrap_or(0) as u8).collect();
            hex = digits.chunks_exact(2).map(|p| p[0] << 4 | p[1]).collect::<Vec<u8>>();
            &hex[..]
        } else {
            encrypted
        };
        let private = decrypt(encrypted, 55665);
        let private = private.get(4..)?;

        let mut units_per_em = 1000.0;
        if let Some(at) = find(clear, b"/FontMatrix") {
            let mut words = Words { data: clear, at: at + 11 };
            words.next(); // [ or {
            if let Some(m) = words.number().filter(|&m| m > 0.0) {
                units_per_em = 1.0 / m;
            }
        }
        let len_iv = find(private, b"/lenIV").and_then(|at| Words { data: private, at: at + 6 }.number()).unwrap_or(4.0) as i32;
        let charstring = |bytes: &[u8]| -> Vec<u8> {
            if len_iv < 0 {
                return bytes.to_vec();
            }
            decrypt(bytes, 4330).get(len_iv as usize..).map(<[u8]>::to_vec).unwrap_or_default()
        };

        let mut subrs = Vec::new();
        if let Some(at) = find(private, b"/Subrs") {
            let mut words = Words { data: private, at: at + 6 };
            let count = words.number()? as usize;
            subrs = vec![Vec::new(); count.min(65536)];
            let mut found = 0;
            while found < count {
                let Some(word) = words.next() else { break };
                if word == b"dup" {
                    let index = words.number()? as usize;
                    let bytes = words.binary()?;
                    if let Some(slot) = subrs.get_mut(index) {
                        *slot = charstring(bytes);
                    }
                    found += 1;
                } else if word == b"/CharStrings" {
                    break;
                }
            }
        }

        let mut names = vec![String::new()];
        let mut charstrings = vec![Vec::new()];
        let at = find(private, b"/CharStrings")?;
        let mut words = Words { data: private, at: at + 12 };
        while let Some(word) = words.next() {
            if word == b"end" {
                break;
            }
            let Some(name) = word.strip_prefix(b"/") else { continue };
            let name = String::from_utf8_lossy(name).into_owned();
            let bytes = words.binary()?;
            if name == ".notdef" {
                charstrings[0] = charstring(bytes);
                names[0] = name;
            } else {
                names.push(name);
                charstrings.push(charstring(bytes));
            }
            if names.len() > 65535 {
                break;
            }
        }
        let by_name: BTreeMap<String, u16> = names.iter().enumerate().filter(|(i, n)| *i != 0 && !n.is_empty()).map(|(i, n)| (n.clone(), i as u16)).collect();

        // The built-in encoding: StandardEncoding, or `dup code /name put`s.
        let mut builtin = [0u16; 256];
        if let Some(at) = find(clear, b"/Encoding") {
            let mut words = Words { data: clear, at: at + 9 };
            if words.next() == Some(b"StandardEncoding") {
                for (code, slot) in builtin.iter_mut().enumerate() {
                    *slot = by_name.get(STANDARD_NAMES[code]).copied().unwrap_or(0);
                }
            } else {
                while let Some(word) = words.next() {
                    if word == b"def" || word == b"readonly" {
                        break;
                    }
                    if word == b"dup"
                        && let Some(code) = words.number()
                        && let Some(name) = words.next().and_then(|n| n.strip_prefix(b"/"))
                        && (0.0..256.0).contains(&code)
                    {
                        builtin[code as usize] = core::str::from_utf8(name).ok().and_then(|n| by_name.get(n)).copied().unwrap_or(0);
                    }
                }
            }
        }
        Some(Type1 { names, by_name, charstrings, subrs, builtin, units_per_em })
    }

    /// The glyph a name draws (0: none).
    pub fn glyph(&self, name: &str) -> u16 {
        self.by_name.get(name).copied().unwrap_or(0)
    }

    /// A glyph's outline, in 1/64ths of a font unit.
    pub fn outline(&self, glyph: u16, sink: &mut dyn Sink) {
        let Some(code) = self.charstrings.get(glyph as usize) else { return };
        let mut m = Machine::new(self, sink, (0.0, 0.0));
        m.run(code, 0);
        m.finish();
        if let Some([asb, adx, ady, base, accent]) = m.seac {
            // An accented character: the base, then the accent moved so
            // its side bearing lands adx past this glyph's.
            let sbx = m.sbx;
            for (code, offset) in [(base, (0.0, 0.0)), (accent, (adx + sbx - asb, ady))] {
                let name = STANDARD_NAMES[(code as usize) & 255];
                let Some(program) = self.charstrings.get(self.glyph(name) as usize).filter(|_| !name.is_empty()) else { continue };
                let mut part = Machine::new(self, &mut *m.sink, offset);
                part.no_seac = true;
                part.run(program, 0);
                part.finish();
            }
        }
    }

    /// A glyph's advance width, in font units.
    pub fn advance(&self, glyph: u16) -> f32 {
        struct Nothing;
        impl Sink for Nothing {
            fn move_to(&mut self, _: i32, _: i32) {}
            fn line_to(&mut self, _: i32, _: i32) {}
            fn quad_to(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn curve_to(&mut self, _: i32, _: i32, _: i32, _: i32, _: i32, _: i32) {}
            fn close(&mut self) {}
        }
        let Some(code) = self.charstrings.get(glyph as usize) else { return 0.0 };
        let mut sink = Nothing;
        let mut m = Machine::new(self, &mut sink, (0.0, 0.0));
        m.width_only = true;
        m.run(code, 0);
        m.width
    }
}

/// The charstring interpreter (Type 1 Font Format, chapter 6).
struct Machine<'a> {
    font: &'a Type1,
    sink: &'a mut dyn Sink,
    stack: Vec<f32>,
    /// What callothersubr left for pop to take.
    results: Vec<f32>,
    x: f32,
    y: f32,
    offset: (f32, f32),
    open: bool,
    /// The points a flex collects (othersubrs 1, 2 and 0).
    flex: Option<Vec<(f32, f32)>>,
    sbx: f32,
    width: f32,
    seac: Option<[f32; 5]>,
    no_seac: bool,
    width_only: bool,
    done: bool,
}

impl<'a> Machine<'a> {
    fn new(font: &'a Type1, sink: &'a mut dyn Sink, offset: (f32, f32)) -> Machine<'a> {
        Machine { font, sink, stack: Vec::new(), results: Vec::new(), x: 0.0, y: 0.0, offset, open: false, flex: None, sbx: 0.0, width: 0.0, seac: None, no_seac: false, width_only: false, done: false }
    }

    fn at(&self, x: f32, y: f32) -> (i32, i32) {
        (((x + self.offset.0) * 64.0) as i32, ((y + self.offset.1) * 64.0) as i32)
    }

    /// The last `n` operands (0 for any missing).
    fn args<const N: usize>(&self) -> [f32; N] {
        let mut out = [0.0; N];
        let start = self.stack.len().saturating_sub(N);
        for (i, v) in self.stack[start..].iter().enumerate() {
            out[N - (self.stack.len() - start) + i] = *v;
        }
        out
    }

    fn move_by(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        if self.flex.is_some() {
            return;
        }
        if self.open {
            self.sink.close();
        }
        let (x, y) = self.at(self.x, self.y);
        self.sink.move_to(x, y);
        self.open = true;
    }

    fn ensure_open(&mut self) {
        if !self.open {
            let (x, y) = self.at(self.x, self.y);
            self.sink.move_to(x, y);
            self.open = true;
        }
    }

    fn line_by(&mut self, dx: f32, dy: f32) {
        self.ensure_open();
        self.x += dx;
        self.y += dy;
        let (x, y) = self.at(self.x, self.y);
        self.sink.line_to(x, y);
    }

    fn curve_to(&mut self, p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) {
        self.ensure_open();
        let (a, b, c) = (self.at(p1.0, p1.1), self.at(p2.0, p2.1), self.at(p3.0, p3.1));
        self.sink.curve_to(a.0, a.1, b.0, b.1, c.0, c.1);
        (self.x, self.y) = p3;
    }

    fn curve_by(&mut self, d: [f32; 6]) {
        let p1 = (self.x + d[0], self.y + d[1]);
        let p2 = (p1.0 + d[2], p1.1 + d[3]);
        let p3 = (p2.0 + d[4], p2.1 + d[5]);
        self.curve_to(p1, p2, p3);
    }

    fn finish(&mut self) {
        if self.open {
            self.sink.close();
            self.open = false;
        }
    }

    fn run(&mut self, code: &[u8], depth: u32) {
        if depth > 10 {
            return;
        }
        let mut i = 0;
        while i < code.len() && !self.done {
            let v = code[i] as i32;
            i += 1;
            match v {
                32..=246 => self.stack.push((v - 139) as f32),
                247..=250 => {
                    self.stack.push(((v - 247) * 256 + *code.get(i).unwrap_or(&0) as i32 + 108) as f32);
                    i += 1;
                }
                251..=254 => {
                    self.stack.push((-(v - 251) * 256 - *code.get(i).unwrap_or(&0) as i32 - 108) as f32);
                    i += 1;
                }
                255 => {
                    let b = code.get(i..i + 4).map_or([0; 4], |b| [b[0], b[1], b[2], b[3]]);
                    self.stack.push(i32::from_be_bytes(b) as f32);
                    i += 4;
                }
                10 => {
                    // callsubr
                    let n = self.stack.pop().unwrap_or(-1.0);
                    if n >= 0.0
                        && let Some(sub) = self.font.subrs.get(n as usize)
                    {
                        self.run(sub, depth + 1);
                    }
                    continue;
                }
                11 => return,
                12 => {
                    let op = *code.get(i).unwrap_or(&0);
                    i += 1;
                    if self.escape(op) {
                        continue;
                    }
                }
                _ => self.command(v),
            }
            if !(32..=255).contains(&v) {
                self.stack.clear();
            }
            if self.width_only && self.width != 0.0 {
                self.done = true;
            }
        }
    }

    fn command(&mut self, op: i32) {
        match op {
            1 | 3 => {} // hstem, vstem
            4 => {
                let [dy] = self.args();
                self.move_by(0.0, dy);
            }
            5 => {
                let [dx, dy] = self.args();
                self.line_by(dx, dy);
            }
            6 => {
                let [dx] = self.args();
                self.line_by(dx, 0.0);
            }
            7 => {
                let [dy] = self.args();
                self.line_by(0.0, dy);
            }
            8 => {
                let d: [f32; 6] = self.args();
                self.curve_by(d);
            }
            9 => {
                // closepath
                if self.open {
                    self.sink.close();
                    self.open = false;
                }
            }
            13 => {
                // hsbw
                let [sbx, wx] = self.args();
                (self.sbx, self.width) = (sbx, wx);
                (self.x, self.y) = (sbx, 0.0);
            }
            14 => self.done = true,
            21 => {
                let [dx, dy] = self.args();
                self.move_by(dx, dy);
            }
            22 => {
                let [dx] = self.args();
                self.move_by(dx, 0.0);
            }
            30 => {
                let [dy1, dx2, dy2, dx3] = self.args();
                self.curve_by([0.0, dy1, dx2, dy2, dx3, 0.0]);
            }
            31 => {
                let [dx1, dx2, dy2, dy3] = self.args();
                self.curve_by([dx1, 0.0, dx2, dy2, 0.0, dy3]);
            }
            _ => {}
        }
    }

    /// A two-byte operator; true if it keeps the stack.
    fn escape(&mut self, op: u8) -> bool {
        match op {
            6 if !self.no_seac => {
                // seac: asb adx ady bchar achar
                self.seac = Some(self.args());
                self.done = true;
            }
            7 => {
                // sbw
                let [sbx, sby, wx, _] = self.args();
                (self.sbx, self.width) = (sbx, wx);
                (self.x, self.y) = (sbx, sby);
            }
            12 => {
                // div
                let b = self.stack.pop().unwrap_or(1.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if b != 0.0 { a / b } else { 0.0 });
                return true;
            }
            16 => {
                // callothersubr: args n which
                let which = self.stack.pop().unwrap_or(-1.0) as i32;
                let n = (self.stack.pop().unwrap_or(0.0).max(0.0) as usize).min(self.stack.len());
                let args = self.stack.split_off(self.stack.len() - n);
                self.results = match which {
                    0 => {
                        // The end of a flex: two curves through its points.
                        if let Some(points) = self.flex.take()
                            && points.len() >= 7
                        {
                            self.curve_to(points[1], points[2], points[3]);
                            self.curve_to(points[4], points[5], points[6]);
                        }
                        vec![self.y, self.x]
                    }
                    1 => {
                        self.flex = Some(Vec::new());
                        Vec::new()
                    }
                    2 => {
                        let point = (self.x, self.y);
                        if let Some(points) = &mut self.flex {
                            points.push(point);
                        }
                        Vec::new()
                    }
                    _ => args.into_iter().rev().collect(),
                };
                return true;
            }
            17 => {
                // pop: what callothersubr left
                let v = self.results.pop().unwrap_or(0.0);
                self.stack.push(v);
                return true;
            }
            33 => {
                // setcurrentpoint
                let [x, y] = self.args();
                (self.x, self.y) = (x, y);
            }
            _ => {} // dotsection, vstem3, hstem3
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decrypts() {
        // Encrypting and decrypting are inverses.
        let plain = b"abcd/lenIV 4 def";
        let mut r: u16 = 55665;
        let cipher: Vec<u8> = plain
            .iter()
            .map(|&p| {
                let c = p ^ (r >> 8) as u8;
                r = (c as u16).wrapping_add(r).wrapping_mul(52845).wrapping_add(22719);
                c
            })
            .collect();
        assert_eq!(decrypt(&cipher, 55665), plain);
    }
}
