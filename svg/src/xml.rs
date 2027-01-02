//! A small, forgiving XML reader: elements, attributes and text into a
//! tree. It skips the prolog, comments, processing instructions and the
//! DOCTYPE (keeping the entities its internal subset declares, which
//! Illustrator's SVGs use), reads CDATA as text, and decodes character and
//! entity references. Badly nested tags close what's open rather than fail.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// An element: its name (with any `svg:` prefix taken off), attributes,
/// and children.
#[derive(Debug, Default)]
pub struct Element {
    pub name: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub parent: Option<usize>,
}

#[derive(Debug)]
pub enum Node {
    Element(usize),
    Text(String),
}

/// A document: its elements, the first being the root.
#[derive(Debug, Default)]
pub struct Document {
    pub elements: Vec<Element>,
}

impl Element {
    /// An attribute's value. `xlink:href` is found as `href` too.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name || (name == "href" && n == "xlink:href"))
            .map(|(_, v)| v.as_str())
    }

    /// The text directly inside it.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for child in &self.children {
            if let Node::Text(t) = child {
                text.push_str(t);
            }
        }
        text
    }
}

impl Document {
    pub fn root(&self) -> Option<&Element> {
        self.elements.first()
    }

    /// The element children of element `index`, as indexes.
    pub fn children(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        self.elements[index].children.iter().filter_map(|child| match child {
            Node::Element(i) => Some(*i),
            Node::Text(_) => None,
        })
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    entities: Vec<(String, String)>,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn skip_past(&mut self, end: &str) {
        match self.rest().find(end) {
            Some(i) => self.at += i + end.len(),
            None => self.at = self.text.len(),
        }
    }

    fn skip_space(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start().len();
    }

    fn name(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '/' | '>' | '=' | '<' | '"' | '\'')).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// Replaces character and entity references.
    fn decode(&self, raw: &str) -> String {
        if !raw.contains('&') {
            return raw.to_string();
        }
        let mut out = String::new();
        let mut rest = raw;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            rest = &rest[i..];
            let Some(end) = rest.char_indices().take_while(|&(i, _)| i < 40).find(|&(_, c)| c == ';').map(|(i, _)| i) else {
                out.push('&');
                rest = &rest[1..];
                continue;
            };
            let name = &rest[1..end];
            let replacement = if let Some(number) = name.strip_prefix('#') {
                let value = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => number.parse().ok(),
                };
                value.and_then(char::from_u32).map(|c| c.to_string())
            } else {
                match name {
                    "lt" => Some("<".into()),
                    "gt" => Some(">".into()),
                    "amp" => Some("&".into()),
                    "quot" => Some("\"".into()),
                    "apos" => Some("'".into()),
                    _ => self.entities.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()),
                }
            };
            match replacement {
                Some(r) => {
                    out.push_str(&r);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// Reads a DOCTYPE, keeping the internal subset's entities.
    fn doctype(&mut self) {
        let rest = self.rest();
        let mut depth = 0;
        let mut end = rest.len();
        let mut quote = None;
        for (i, c) in rest.char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '[') => depth += 1,
                (None, ']') => depth -= 1,
                (None, '>') if depth <= 0 => {
                    end = i + 1;
                    break;
                }
                _ => {}
            }
        }
        let body = &rest[..end];
        let mut search = body;
        while let Some(i) = search.find("<!ENTITY") {
            search = &search[i + 8..];
            let declaration = search.trim_start();
            let name_end = declaration.find(char::is_whitespace).unwrap_or(declaration.len());
            let name = &declaration[..name_end];
            let after = declaration[name_end..].trim_start();
            if let Some(q @ ('"' | '\'')) = after.chars().next() {
                if let Some(close) = after[1..].find(q) {
                    let value = self.decode(&after[1..1 + close]);
                    self.entities.push((name.to_string(), value));
                }
            }
        }
        self.at += end;
    }
}

/// Reads a document.
pub fn parse(text: &str) -> Document {
    let mut reader = Reader { text: text.trim_start_matches('\u{FEFF}'), at: 0, entities: Vec::new() };
    let mut document = Document::default();
    let mut open: Vec<usize> = Vec::new();
    let add_child = |document: &mut Document, open: &[usize], node: Node| {
        if let Some(&parent) = open.last() {
            document.elements[parent].children.push(node);
        }
    };
    while reader.at < reader.text.len() {
        let rest = reader.rest();
        let Some(lt) = rest.find('<') else {
            add_child(&mut document, &open, Node::Text(reader.decode(rest)));
            break;
        };
        if lt > 0 {
            let text = reader.decode(&rest[..lt]);
            add_child(&mut document, &open, Node::Text(text));
            reader.at += lt;
            continue;
        }
        let rest = reader.rest();
        if rest.starts_with("<!--") {
            reader.skip_past("-->");
        } else if rest.starts_with("<![CDATA[") {
            let body = &rest[9..];
            let end = body.find("]]>").unwrap_or(body.len());
            add_child(&mut document, &open, Node::Text(body[..end].to_string()));
            reader.at += 9 + end + 3.min(body.len() - end);
        } else if rest.starts_with("<!") {
            reader.doctype();
        } else if rest.starts_with("<?") {
            reader.skip_past("?>");
        } else if rest.starts_with("</") {
            reader.at += 2;
            let name = strip_prefix(reader.name());
            reader.skip_past(">");
            // Close up to the matching element (or nothing, if none is
            // open).
            if let Some(depth) = open.iter().rposition(|&e| document.elements[e].name == name) {
                open.truncate(depth);
            }
        } else {
            reader.at += 1;
            let name = strip_prefix(reader.name());
            if name.is_empty() {
                add_child(&mut document, &open, Node::Text("<".into()));
                continue;
            }
            let index = document.elements.len();
            let mut element = Element { name: name.to_string(), parent: open.last().copied(), ..Element::default() };
            let mut closed = false;
            loop {
                reader.skip_space();
                let rest = reader.rest();
                if rest.is_empty() {
                    break;
                }
                if rest.starts_with("/>") {
                    reader.at += 2;
                    closed = true;
                    break;
                }
                if rest.starts_with('>') {
                    reader.at += 1;
                    break;
                }
                let attribute = reader.name();
                if attribute.is_empty() {
                    reader.at += rest.chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                reader.skip_space();
                let value = if reader.rest().starts_with('=') {
                    reader.at += 1;
                    reader.skip_space();
                    let rest = reader.rest();
                    match rest.chars().next() {
                        Some(q @ ('"' | '\'')) => {
                            let end = rest[1..].find(q).map_or(rest.len(), |e| e + 1);
                            reader.at += (end + 1).min(rest.len());
                            reader.decode(&rest[1..end])
                        }
                        _ => {
                            let end = rest.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(rest.len());
                            reader.at += end;
                            reader.decode(&rest[..end])
                        }
                    }
                } else {
                    String::new()
                };
                let attribute = attribute.strip_prefix("svg:").unwrap_or(attribute);
                element.attributes.push((attribute.to_string(), value));
            }
            add_child(&mut document, &open, Node::Element(index));
            if open.is_empty() && index > 0 {
                // A second root: keep it under the first.
                element.parent = Some(0);
                document.elements[0].children.push(Node::Element(index));
            }
            document.elements.push(element);
            if !closed {
                open.push(index);
            }
        }
    }
    document
}

fn strip_prefix(name: &str) -> &str {
    name.strip_prefix("svg:").unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_document() {
        let document = parse(
            "\u{FEFF}<?xml version=\"1.0\"?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x.dtd\" [\n<!ENTITY ns \"http://www.w3.org/2000/svg\">\n]>\n\
             <!-- a comment --><svg xmlns=\"&ns;\" width='10'><g id=\"a&amp;b\"><path d=\"M0 0\"/><svg:rect x=1 /></g>\
             <style><![CDATA[ .a > b { fill: red } ]]></style><text>A&#x42;&#67;</text></svg>",
        );
        let root = document.root().unwrap();
        assert_eq!(root.name, "svg");
        assert_eq!(root.attribute("xmlns"), Some("http://www.w3.org/2000/svg"));
        assert_eq!(root.attribute("width"), Some("10"));
        let children: Vec<_> = document.children(0).collect();
        assert_eq!(children.len(), 3);
        let g = &document.elements[children[0]];
        assert_eq!(g.attribute("id"), Some("a&b"));
        let shapes: Vec<_> = document.children(children[0]).map(|i| document.elements[i].name.as_str()).collect();
        assert_eq!(shapes, ["path", "rect"]);
        assert_eq!(document.elements[children[1]].text(), " .a > b { fill: red } ");
        assert_eq!(document.elements[children[2]].text(), "ABC");
    }

    #[test]
    fn survives_bad_documents() {
        for text in ["", "<", "<svg", "<svg a=\"1", "</g></svg>", "<svg><g></svg><rect/>", "<svg>&#xFFFFFFFF;&;&bogus;</svg>", "<<<>>>", "<!DOCTYPE [ ["] {
            let _ = parse(text);
        }
        let document = parse("<svg><g><rect/></svg><circle/>");
        assert_eq!(document.elements.len(), 4);
    }
}
