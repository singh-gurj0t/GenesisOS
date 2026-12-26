//! A PDF file: where its objects are (cross-reference tables and streams,
//! following /Prev to older ones; or, if those are damaged, found by
//! scanning), objects inside object streams, and the page tree.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::crypt::Crypt;
use crate::font::PdfFont;
use crate::filter;
use crate::object::{Dict, Lexer, Object, Stream, Token};

pub type Result<T> = core::result::Result<T, &'static str>;

#[derive(Clone, Copy, Debug)]
enum Entry {
    Offset(usize),
    /// The `index`th object in object stream `stream`.
    Packed(u32, usize),
}

/// A page: its dictionary, with what it inherits from the page tree.
#[derive(Clone, Debug)]
pub struct Page {
    pub dict: Dict,
    pub resources: Dict,
    /// The visible area, in points: x0, y0, x1, y1.
    pub crop: [f32; 4],
    /// Clockwise turns of 90 degrees.
    pub rotate: i32,
}

impl Page {
    /// The page's size as shown, in points (turned if it's rotated).
    pub fn size(&self) -> (f32, f32) {
        let (w, h) = (self.crop[2] - self.crop[0], self.crop[3] - self.crop[1]);
        if self.rotate % 2 == 1 { (h, w) } else { (w, h) }
    }
}

pub struct Document {
    /// The file, which other documents opened from it share.
    data: Arc<[u8]>,
    xref: BTreeMap<u32, Entry>,
    pub trailer: Dict,
    pub pages: Vec<Page>,
    cache: RefCell<BTreeMap<u32, Object>>,
    /// Object streams already unpacked: each object's offset in the data.
    packed: RefCell<BTreeMap<u32, Rc<(Vec<u8>, Vec<(u32, usize)>)>>>,
    /// An encrypted file's decryption, and its Encrypt dictionary's object
    /// (which isn't encrypted).
    crypt: Option<Crypt>,
    encrypt_object: Option<u32>,
    /// Fonts already loaded, by object number, kept from page to page with
    /// the glyphs they've drawn (loaded with the first fallbacks given).
    pub(crate) fonts: RefCell<BTreeMap<u32, Rc<PdfFont>>>,
}

impl Document {
    pub fn open(data: Vec<u8>) -> Result<Document> {
        Document::open_shared(Arc::from(data))
    }

    /// Opens a file whose bytes other documents share: each thread that
    /// draws pages at once has a document of its own (with its own caches),
    /// all reading one copy of the file.
    pub fn open_shared(data: Arc<[u8]>) -> Result<Document> {
        let start = find(&data, b"%PDF-").ok_or("not a PDF file")?;
        let data = if start > 0 && start < 1024 { Arc::from(&data[start..]) } else { data };
        let mut doc = Document { data, xref: BTreeMap::new(), trailer: Dict::default(), pages: Vec::new(), cache: RefCell::new(BTreeMap::new()), packed: RefCell::new(BTreeMap::new()), crypt: None, encrypt_object: None, fonts: RefCell::default() };
        if doc.read_xref().is_err() {
            doc.rebuild();
        }
        // Encrypted: its Encrypt dictionary (read as it is), the first ID,
        // and from them the key; then everything read again, decrypted.
        if let Some(encrypt) = doc.trailer.get(b"Encrypt").cloned() {
            if let Object::Ref(n, _) = encrypt {
                doc.encrypt_object = Some(n);
            }
            let dict = doc.resolve(&encrypt);
            let dict = dict.as_dict().ok_or("its encryption is damaged")?;
            let id = doc.get_in(&doc.trailer, b"ID");
            let id = id.as_array().and_then(|a| a.first()).and_then(Object::as_bytes).unwrap_or(&[]).to_vec();
            doc.crypt = Some(Crypt::new(dict, &id)?);
            doc.cache.borrow_mut().clear();
            doc.packed.borrow_mut().clear();
        }
        if doc.root().is_none() {
            doc.rebuild();
        }
        doc.pages = doc.collect_pages();
        if doc.pages.is_empty() {
            // Maybe the tables were wrong after all.
            doc.rebuild();
            doc.pages = doc.collect_pages();
        }
        if doc.pages.is_empty() {
            return Err("it has no pages");
        }
        Ok(doc)
    }

    fn root(&self) -> Option<Dict> {
        self.resolve(self.trailer.get(b"Root")?).as_dict().cloned()
    }

    /// Reads the cross-reference sections from `startxref` back.
    fn read_xref(&mut self) -> Result<()> {
        let tail = self.data.len().saturating_sub(2048);
        let at = rfind(&self.data[tail..], b"startxref").ok_or("no startxref")? + tail;
        let mut lexer = Lexer::new(&self.data, at + 9);
        let mut offset = lexer.object().and_then(|o| o.as_i64()).ok_or("no xref offset")? as usize;
        let mut seen = Vec::new();
        let mut first = true;
        while offset > 0 && offset < self.data.len() && !seen.contains(&offset) && seen.len() < 64 {
            seen.push(offset);
            let trailer = self.read_section(offset)?;
            if first {
                self.trailer = trailer.clone();
                first = false;
            }
            // A hybrid file's cross-reference stream.
            if let Some(x) = trailer.get(b"XRefStm").and_then(Object::as_i64) {
                let _ = self.read_section(x as usize);
            }
            offset = trailer.get(b"Prev").and_then(Object::as_i64).unwrap_or(0) as usize;
        }
        Ok(())
    }

    /// One section (a table and its trailer, or a stream); entries already
    /// known (from newer sections) stay.
    fn read_section(&mut self, offset: usize) -> Result<Dict> {
        let mut lexer = Lexer::new(&self.data, offset);
        lexer.skip_white();
        if self.data[lexer.at..].starts_with(b"xref") {
            lexer.at += 4;
            loop {
                let save = lexer.at;
                match lexer.token() {
                    Some(Token::Object(Object::Int(first))) => {
                        let count = lexer.object().and_then(|o| o.as_i64()).ok_or("a damaged xref")?;
                        // Each entry: offset, generation, n (in use) or f
                        // (read as words: some files' lines aren't 20 bytes).
                        for i in 0..count.clamp(0, 1 << 24) as u32 {
                            let at = lexer.object().and_then(|o| o.as_i64()).ok_or("a damaged xref")?;
                            lexer.object().ok_or("a damaged xref")?;
                            let in_use = matches!(lexer.token(), Some(Token::Keyword(k)) if k == b"n");
                            if in_use && at > 0 {
                                self.xref.entry(first as u32 + i).or_insert(Entry::Offset(at as usize));
                            }
                        }
                    }
                    Some(Token::Keyword(k)) if k == b"trailer" => {
                        return lexer.object().and_then(|o| o.as_dict().cloned()).ok_or("a damaged trailer");
                    }
                    _ => {
                        let _ = save;
                        return Err("a damaged xref");
                    }
                }
            }
        }
        // A cross-reference stream.
        let (_, _, object) = self.parse_at(offset).ok_or("a damaged xref stream")?;
        let Object::Stream(stream) = object else { return Err("a damaged xref stream") };
        let data = self.decode(&stream)?;
        let widths: Vec<usize> = stream.dict.get(b"W").and_then(Object::as_array).ok_or("no /W")?.iter().map(|w| w.as_i64().unwrap_or(0).clamp(0, 8) as usize).collect();
        if widths.len() < 3 {
            return Err("a damaged /W");
        }
        let size = stream.dict.get(b"Size").and_then(Object::as_i64).unwrap_or(0);
        let index: Vec<i64> = match stream.dict.get(b"Index").and_then(Object::as_array) {
            Some(a) => a.iter().filter_map(Object::as_i64).collect(),
            None => alloc::vec![0, size],
        };
        let row = widths.iter().sum::<usize>();
        let mut at = 0;
        for pair in index.chunks(2) {
            let (first, count) = (pair[0], *pair.get(1).unwrap_or(&0));
            for i in 0..count.max(0) {
                let Some(entry) = data.get(at..at + row) else { break };
                at += row;
                let field = |n: usize| -> u64 {
                    let start: usize = widths[..n].iter().sum();
                    entry[start..start + widths[n]].iter().fold(0, |v, &b| v << 8 | b as u64)
                };
                let kind = if widths[0] == 0 { 1 } else { field(0) };
                let number = (first + i) as u32;
                let value = match kind {
                    1 => Entry::Offset(field(1) as usize),
                    2 => Entry::Packed(field(1) as u32, field(2) as usize),
                    _ => continue,
                };
                self.xref.entry(number).or_insert(value);
            }
        }
        Ok(stream.dict.clone())
    }

    /// Finds every "n g obj" in the file, when its tables can't be trusted.
    fn rebuild(&mut self) {
        self.xref.clear();
        self.cache.borrow_mut().clear();
        let mut at = 0;
        let mut trailer: Option<Dict> = None;
        while let Some(found) = find(&self.data[at..], b"obj") {
            let end = at + found;
            at = end + 3;
            // Back over "n g ".
            let mut i = end;
            let skip_back = |i: &mut usize, digits: bool, data: &[u8]| {
                let start = *i;
                while *i > 0 && (if digits { data[*i - 1].is_ascii_digit() } else { data[*i - 1] == b' ' || data[*i - 1] == b'\r' || data[*i - 1] == b'\n' }) {
                    *i -= 1;
                }
                *i < start
            };
            if !skip_back(&mut i, false, &self.data) || !skip_back(&mut i, true, &self.data) {
                continue;
            }
            let generation_start = i;
            if !skip_back(&mut i, false, &self.data) || !skip_back(&mut i, true, &self.data) {
                continue;
            }
            let number = parse_u64(&self.data[i..generation_start]) as u32;
            self.xref.insert(number, Entry::Offset(i));
            // Objects in object streams.
            if let Some((_, _, Object::Stream(s))) = self.parse_at(i) {
                if s.dict.get(b"Type").and_then(Object::as_name) == Some(b"ObjStm")
                    && let Ok((_, offsets)) = self.unpack(number, &s)
                {
                    for (index, &(n, _)) in offsets.iter().enumerate() {
                        self.xref.entry(n).or_insert(Entry::Packed(number, index));
                    }
                }
                if s.dict.get(b"Type").and_then(Object::as_name) == Some(b"XRef") && s.dict.get(b"Root").is_some() {
                    trailer = Some(s.dict.clone());
                }
            }
        }
        // The last trailer dictionary, or a catalog found by looking.
        if let Some(t) = rfind(&self.data, b"trailer").and_then(|t| Lexer::new(&self.data, t + 7).object()).and_then(|o| o.as_dict().cloned()) {
            trailer = Some(t);
        }
        if trailer.as_ref().is_none_or(|t| t.get(b"Root").is_none()) {
            let numbers: Vec<u32> = self.xref.keys().copied().collect();
            for n in numbers {
                if let Some(d) = self.get(n).as_dict()
                    && d.get(b"Type").and_then(Object::as_name) == Some(b"Catalog")
                {
                    trailer = Some(Dict(alloc::vec![(b"Root".to_vec(), Object::Ref(n, 0))]));
                    break;
                }
            }
        }
        self.trailer = trailer.unwrap_or_default();
    }

    /// The object at `offset` ("n g obj ..."), with its stream if it has one.
    fn parse_at(&self, offset: usize) -> Option<(u32, u16, Object)> {
        let mut lexer = Lexer::new(&self.data, offset);
        let number = lexer.object()?.as_i64()? as u32;
        let generation = lexer.object()?.as_i64()?.clamp(0, 65535) as u16;
        match lexer.token()? {
            Token::Keyword(k) if k == b"obj" => {}
            _ => return None,
        }
        let object = lexer.object()?;
        let Object::Dict(dict) = object else { return Some((number, generation, object)) };
        match lexer.token() {
            Some(Token::Keyword(k)) if k == b"stream" => {}
            _ => return Some((number, generation, Object::Dict(dict))),
        }
        // The data starts after the end of line.
        let mut start = lexer.at;
        if self.data.get(start) == Some(&b'\r') {
            start += 1;
        }
        if self.data.get(start) == Some(&b'\n') {
            start += 1;
        }
        let length = match dict.get(b"Length") {
            Some(Object::Int(n)) => Some(*n as usize),
            Some(Object::Ref(n, _)) if *n != number => self.get(*n).as_i64().map(|n| n as usize),
            _ => None,
        };
        let end = match length {
            Some(n) if start + n <= self.data.len() && self.data[start + n..].iter().take(32).copied().collect::<Vec<u8>>().windows(9).any(|w| w == b"endstream") => start + n,
            _ => {
                let e = find(&self.data[start..], b"endstream").map_or(self.data.len(), |e| start + e);
                // Trim the end of line before "endstream".
                let mut e2 = e;
                while e2 > start && matches!(self.data[e2 - 1], b'\r' | b'\n') {
                    e2 -= 1;
                }
                e2
            }
        };
        Some((number, generation, Object::Stream(Rc::new(Stream { dict, data: self.data[start..end].to_vec() }))))
    }

    /// Object `number` (Null if there's none).
    pub fn get(&self, number: u32) -> Object {
        if let Some(o) = self.cache.borrow().get(&number) {
            return o.clone();
        }
        let object = match self.xref.get(&number) {
            Some(&Entry::Offset(at)) => self.parse_at(at).filter(|(n, _, _)| *n == number).map(|(_, generation, o)| self.decrypted(number, generation, o)),
            Some(&Entry::Packed(stream, index)) => self.packed_object(stream, index, number),
            None => None,
        }
        .unwrap_or(Object::Null);
        self.cache.borrow_mut().insert(number, object.clone());
        object
    }

    /// An object read from the file, decrypted if the file is encrypted (but
    /// for the Encrypt dictionary and cross-reference streams).
    fn decrypted(&self, number: u32, generation: u16, object: Object) -> Object {
        let Some(crypt) = &self.crypt else { return object };
        if self.encrypt_object == Some(number) {
            return object;
        }
        match object {
            Object::Stream(s) => {
                let mut dict = Object::Dict(s.dict.clone());
                crypt.decrypt_strings(number, generation, &mut dict);
                let Object::Dict(dict) = dict else { unreachable!() };
                if dict.get(b"Type").and_then(Object::as_name) == Some(b"XRef") {
                    return Object::Stream(s);
                }
                let data = crypt.decrypt_stream(number, generation, &s.data);
                Object::Stream(Rc::new(Stream { dict, data }))
            }
            mut other => {
                crypt.decrypt_strings(number, generation, &mut other);
                other
            }
        }
    }

    fn packed_object(&self, stream: u32, index: usize, number: u32) -> Option<Object> {
        let packed = self.packed.borrow().get(&stream).cloned();
        let packed = match packed {
            Some(p) => p,
            None => {
                let Object::Stream(s) = self.get(stream) else { return None };
                let p = Rc::new(self.unpack(stream, &s).ok()?);
                self.packed.borrow_mut().insert(stream, p.clone());
                p
            }
        };
        let (data, offsets) = &*packed;
        let &(n, at) = offsets.get(index).filter(|(n, _)| *n == number).or_else(|| offsets.iter().find(|(n, _)| *n == number))?;
        let _ = n;
        Lexer::new(data, at).object()
    }

    /// An object stream's data, and each object's (number, offset).
    fn unpack(&self, _number: u32, stream: &Stream) -> Result<(Vec<u8>, Vec<(u32, usize)>)> {
        let data = self.decode(stream)?;
        let count = stream.dict.get(b"N").and_then(Object::as_i64).unwrap_or(0).clamp(0, 1 << 20) as usize;
        let first = stream.dict.get(b"First").and_then(Object::as_i64).unwrap_or(0) as usize;
        let mut lexer = Lexer::new(&data, 0);
        let mut offsets = Vec::with_capacity(count);
        for _ in 0..count {
            let (Some(n), Some(at)) = (lexer.object().and_then(|o| o.as_i64()), lexer.object().and_then(|o| o.as_i64())) else { break };
            offsets.push((n as u32, first + at as usize));
        }
        Ok((data, offsets))
    }

    /// Follows references to the object itself.
    pub fn resolve(&self, object: &Object) -> Object {
        let mut object = object.clone();
        for _ in 0..16 {
            match object {
                Object::Ref(n, _) => object = self.get(n),
                _ => return object,
            }
        }
        Object::Null
    }

    /// `dict[key]`, references followed.
    pub fn get_in(&self, dict: &Dict, key: &[u8]) -> Object {
        dict.get(key).map_or(Object::Null, |o| self.resolve(o))
    }

    /// A stream's data, decoded (stopping at an image codec).
    pub fn decode_with_codec(&self, stream: &Stream) -> Result<(Vec<u8>, Option<filter::Codec>)> {
        let filters = self.get_in(&stream.dict, b"Filter");
        let params = self.get_in(&stream.dict, b"DecodeParms");
        let names: Vec<Vec<u8>> = match &filters {
            Object::Name(n) => alloc::vec![n.clone()],
            Object::Array(a) => a.iter().filter_map(|f| self.resolve(f).as_name().map(<[u8]>::to_vec)).collect(),
            _ => Vec::new(),
        };
        let params: Vec<Option<Dict>> = match &params {
            Object::Dict(d) => alloc::vec![Some(d.clone())],
            Object::Array(a) => a.iter().map(|p| self.resolve(p).as_dict().cloned()).collect(),
            _ => Vec::new(),
        };
        let names: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
        let params: Vec<Option<&Dict>> = params.iter().map(Option::as_ref).collect();
        filter::decode(stream.data.clone(), &names, &params)
    }

    pub fn decode(&self, stream: &Stream) -> Result<Vec<u8>> {
        self.decode_with_codec(stream).map(|(d, _)| d)
    }

    /// The pages, in order, with what they inherit.
    fn collect_pages(&self) -> Vec<Page> {
        let mut pages = Vec::new();
        let Some(root) = self.root() else { return pages };
        let tree = self.get_in(&root, b"Pages");
        let mut visited: Vec<u32> = Vec::new();
        self.walk(&tree, &Dict::default(), None, 0, &mut pages, &mut visited, 0);
        pages
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(&self, node: &Object, resources: &Dict, media: Option<[f32; 4]>, rotate: i32, pages: &mut Vec<Page>, visited: &mut Vec<u32>, depth: usize) {
        let Some(dict) = node.as_dict() else { return };
        if depth > 64 || pages.len() > 100_000 {
            return;
        }
        let resources = match self.get_in(dict, b"Resources") {
            Object::Dict(d) => d,
            _ => resources.clone(),
        };
        let rectangle = |key: &[u8]| -> Option<[f32; 4]> {
            let a = self.get_in(dict, key);
            let v: Vec<f32> = a.as_array()?.iter().filter_map(|o| self.resolve(o).as_f32()).collect();
            (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
        };
        let media = rectangle(b"MediaBox").or(media);
        let rotate = self.get_in(dict, b"Rotate").as_i64().map_or(rotate, |r| r as i32);
        let kids = self.get_in(dict, b"Kids");
        let is_page = dict.get(b"Type").and_then(Object::as_name) == Some(b"Page") || kids.as_array().is_none();
        if is_page {
            let media = media.unwrap_or([0.0, 0.0, 612.0, 792.0]);
            let crop = rectangle(b"CropBox").map_or(media, |c| [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])]);
            let crop = if crop[2] - crop[0] < 1.0 || crop[3] - crop[1] < 1.0 { media } else { crop };
            pages.push(Page { dict: dict.clone(), resources, crop, rotate: rotate.rem_euclid(360) / 90 });
            return;
        }
        for kid in kids.as_array().unwrap_or(&[]) {
            if let Object::Ref(n, _) = kid {
                if visited.contains(n) {
                    continue;
                }
                visited.push(*n);
            }
            let child = self.resolve(kid);
            self.walk(&child, &resources, media, rotate, pages, visited, depth + 1);
        }
    }

    /// The document's title, if its Info dictionary has one.
    /// The file's bytes, to open the same document again on another thread
    /// (`open_shared`).
    pub fn bytes(&self) -> Arc<[u8]> {
        self.data.clone()
    }

    pub fn title(&self) -> Option<alloc::string::String> {
        let info = self.get_in(&self.trailer, b"Info");
        let title = self.get_in(info.as_dict()?, b"Title");
        let text = crate::text_string(title.as_bytes()?);
        Some(text).filter(|t| !t.trim().is_empty())
    }
}

pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn parse_u64(digits: &[u8]) -> u64 {
    digits.iter().filter(|b| b.is_ascii_digit()).fold(0u64, |v, &b| v.saturating_mul(10).saturating_add((b - b'0') as u64))
}
