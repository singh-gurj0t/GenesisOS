//! PDF's objects (ISO 32000-1, 7.3) and the parser that reads them: null,
//! booleans, numbers, strings (literal and hex), names, arrays,
//! dictionaries, streams and references to indirect objects.

use alloc::rc::Rc;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Object {
    Null,
    Bool(bool),
    Int(i64),
    Real(f32),
    String(Vec<u8>),
    Name(Vec<u8>),
    Array(Vec<Object>),
    Dict(Dict),
    Stream(Rc<Stream>),
    Ref(u32, u16),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dict(pub Vec<(Vec<u8>, Object)>);

#[derive(Debug, PartialEq)]
pub struct Stream {
    pub dict: Dict,
    /// As stored: still encoded by its filters.
    pub data: Vec<u8>,
}

impl Dict {
    pub fn get(&self, key: &[u8]) -> Option<&Object> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

impl Object {
    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Object::Int(i) => Some(i as f32),
            Object::Real(r) => Some(r),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Object::Int(i) => Some(i),
            Object::Real(r) => Some(r as i64),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Object::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Object::Dict(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Object]> {
        match self {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Object::String(s) => Some(s),
            _ => None,
        }
    }
}

pub fn is_white(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

pub fn is_delimiter(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// What the lexer finds: an object's start, or a keyword (`obj`, `R`,
/// an operator in a content stream...).
#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Object(Object),
    ArrayStart,
    ArrayEnd,
    DictStart,
    DictEnd,
    Keyword(Vec<u8>),
}

pub struct Lexer<'a> {
    pub data: &'a [u8],
    pub at: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8], at: usize) -> Lexer<'a> {
        Lexer { data, at }
    }

    pub fn skip_white(&mut self) {
        while self.at < self.data.len() {
            let b = self.data[self.at];
            if is_white(b) {
                self.at += 1;
            } else if b == b'%' {
                while self.at < self.data.len() && !matches!(self.data[self.at], b'\r' | b'\n') {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
    }

    pub fn token(&mut self) -> Option<Token> {
        self.skip_white();
        let b = *self.data.get(self.at)?;
        self.at += 1;
        Some(match b {
            b'[' => Token::ArrayStart,
            b']' => Token::ArrayEnd,
            b'<' if self.data.get(self.at) == Some(&b'<') => {
                self.at += 1;
                Token::DictStart
            }
            b'>' if self.data.get(self.at) == Some(&b'>') => {
                self.at += 1;
                Token::DictEnd
            }
            b'<' => Token::Object(Object::String(self.hex_string())),
            b'(' => Token::Object(Object::String(self.literal_string())),
            b'/' => Token::Object(Object::Name(self.name())),
            b'{' | b'}' => Token::Keyword(alloc::vec![b]),
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                self.at -= 1;
                self.number()
            }
            b')' | b'>' => Token::Keyword(alloc::vec![b]),
            _ => {
                let start = self.at - 1;
                while self.at < self.data.len() && !is_white(self.data[self.at]) && !is_delimiter(self.data[self.at]) {
                    self.at += 1;
                }
                let word = &self.data[start..self.at];
                match word {
                    b"true" => Token::Object(Object::Bool(true)),
                    b"false" => Token::Object(Object::Bool(false)),
                    b"null" => Token::Object(Object::Null),
                    _ => Token::Keyword(word.to_vec()),
                }
            }
        })
    }

    fn number(&mut self) -> Token {
        let start = self.at;
        let mut negative = false;
        if matches!(self.data[self.at], b'+' | b'-') {
            negative = self.data[self.at] == b'-';
            self.at += 1;
            // ("--5" and the like turn up; take the last sign.)
            while self.at < self.data.len() && matches!(self.data[self.at], b'+' | b'-') {
                self.at += 1;
            }
        }
        let (mut whole, mut fraction, mut scale, mut real, mut digits) = (0i64, 0i64, 1i64, false, 0);
        while self.at < self.data.len() {
            match self.data[self.at] {
                c @ b'0'..=b'9' => {
                    if real {
                        if scale < 1_000_000_000 {
                            fraction = fraction * 10 + (c - b'0') as i64;
                            scale *= 10;
                        }
                    } else {
                        whole = whole.saturating_mul(10).saturating_add((c - b'0') as i64);
                    }
                    digits += 1;
                }
                b'.' if !real => real = true,
                _ => break,
            }
            self.at += 1;
        }
        if digits == 0 && self.at == start + 1 {
            return Token::Keyword(self.data[start..self.at].to_vec());
        }
        let sign = if negative { -1 } else { 1 };
        if real {
            Token::Object(Object::Real(sign as f32 * (whole as f32 + fraction as f32 / scale as f32)))
        } else {
            Token::Object(Object::Int(sign * whole))
        }
    }

    fn name(&mut self) -> Vec<u8> {
        let mut name = Vec::new();
        while self.at < self.data.len() && !is_white(self.data[self.at]) && !is_delimiter(self.data[self.at]) {
            let b = self.data[self.at];
            self.at += 1;
            if b == b'#'
                && let (Some(h), Some(l)) = (self.data.get(self.at).and_then(|&c| hex(c)), self.data.get(self.at + 1).and_then(|&c| hex(c)))
            {
                name.push(h << 4 | l);
                self.at += 2;
                continue;
            }
            name.push(b);
        }
        name
    }

    fn hex_string(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut high = None;
        while let Some(&b) = self.data.get(self.at) {
            self.at += 1;
            if b == b'>' {
                break;
            }
            if let Some(v) = hex(b) {
                match high.take() {
                    None => high = Some(v),
                    Some(h) => out.push(h << 4 | v),
                }
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        out
    }

    fn literal_string(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut depth = 1;
        while let Some(&b) = self.data.get(self.at) {
            self.at += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b);
                }
                b'\\' => {
                    let Some(&e) = self.data.get(self.at) else { break };
                    self.at += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.data.get(self.at) {
                                    Some(&d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.at += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        b'\r' => {
                            if self.data.get(self.at) == Some(&b'\n') {
                                self.at += 1;
                            }
                        }
                        b'\n' => {}
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    // An end of line in a string is a line feed.
                    if self.data.get(self.at) == Some(&b'\n') {
                        self.at += 1;
                    }
                    out.push(b'\n');
                }
                _ => out.push(b),
            }
        }
        out
    }

    /// An object (references `n g R` included), given its first token.
    pub fn object_from(&mut self, first: Token, depth: usize) -> Option<Object> {
        if depth > 64 {
            return None;
        }
        Some(match first {
            Token::Object(Object::Int(n)) => {
                // "n g R"?
                let save = self.at;
                if let Some(Token::Object(Object::Int(g))) = self.token() {
                    let after = self.at;
                    if let Some(Token::Keyword(k)) = self.token()
                        && k == b"R"
                        && n >= 0
                        && (0..=65535).contains(&g)
                    {
                        return Some(Object::Ref(n as u32, g as u16));
                    }
                    let _ = after;
                }
                self.at = save;
                Object::Int(n)
            }
            Token::Object(o) => o,
            Token::ArrayStart => {
                let mut items = Vec::new();
                loop {
                    let t = self.token()?;
                    if t == Token::ArrayEnd {
                        break;
                    }
                    if let Token::Keyword(_) = t {
                        continue;
                    }
                    items.push(self.object_from(t, depth + 1)?);
                }
                Object::Array(items)
            }
            Token::DictStart => Object::Dict(self.dict_body(depth)?),
            _ => return None,
        })
    }

    /// A dictionary's entries, after its `<<`.
    pub fn dict_body(&mut self, depth: usize) -> Option<Dict> {
        let mut entries = Vec::new();
        loop {
            let t = self.token()?;
            match t {
                Token::DictEnd => break,
                Token::Object(Object::Name(key)) => {
                    let t = self.token()?;
                    if t == Token::DictEnd {
                        entries.push((key, Object::Null));
                        break;
                    }
                    let value = self.object_from(t, depth + 1).unwrap_or(Object::Null);
                    entries.push((key, value));
                }
                _ => {}
            }
        }
        Some(Dict(entries))
    }

    pub fn object(&mut self) -> Option<Object> {
        let t = self.token()?;
        self.object_from(t, 0)
    }
}

pub fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_objects() {
        let mut l = Lexer::new(b"<< /Type /Page /Kids [1 0 R 2 0 R] /N 3.5 /S (a\\(b\\)c\\101) /H <414> /Neg -.5 >>", 0);
        let o = l.object().unwrap();
        let d = o.as_dict().unwrap();
        assert_eq!(d.get(b"Type"), Some(&Object::Name(b"Page".to_vec())));
        assert_eq!(d.get(b"Kids").unwrap().as_array().unwrap(), &[Object::Ref(1, 0), Object::Ref(2, 0)]);
        assert_eq!(d.get(b"N"), Some(&Object::Real(3.5)));
        assert_eq!(d.get(b"S"), Some(&Object::String(b"a(b)cA".to_vec())));
        assert_eq!(d.get(b"H"), Some(&Object::String(b"A@".to_vec())));
        assert_eq!(d.get(b"Neg"), Some(&Object::Real(-0.5)));
    }

    #[test]
    fn names_with_hex() {
        let mut l = Lexer::new(b"/A#20B", 0);
        assert_eq!(l.object(), Some(Object::Name(b"A B".to_vec())));
    }
}
