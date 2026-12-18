//! Style sheets (CSS): reading them, and working out each element's style
//! (the cascade): which rules pick it (by selector, with `@media` for the
//! window's width and dark or light), which win (`!important`, then the
//! `style` attribute, then specificity, then order), and what's inherited.
//! Custom properties (`--name`) and `var()` work, as sites' colours
//! nowadays come from them.
//!
//! Only what Browser draws is worked out: whether an element shows at all
//! (`display: none`, `visibility`, and the ways sites hide text meant
//! only for screen readers), whether it's a block or runs on in a line,
//! bold, italic, monospace, size, colour, background, alignment,
//! underlines, spacing kept (`white-space: pre`), capitals, and list
//! markers; and its box ([`Boxes`]): margins, padding, borders, sizes,
//! and how it lays out what's in it (flexbox, grid, tables), which
//! `boxes` uses.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::dom::{DOCUMENT, Data, Key, Need, NodeId, Selector, Tree};

/// A colour as 0xRRGGBB.
pub type Rgb = u32;

/// The most rules kept from all of a page's style sheets, and the deepest
/// `@media` or `var()` nesting followed.
const MAX_RULES: usize = 60_000;
const MAX_NESTING: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

struct Rule {
    selector: Selector,
    /// What the element's ancestors must have, for it to match.
    needs: Vec<Need>,
    specificity: (u32, u32, u32),
    declarations: Rc<Vec<Declaration>>,
    /// The `@media` conditions it's inside (all must hold).
    media: Rc<Vec<String>>,
}

/// A style sheet, read.
#[derive(Default)]
pub struct Sheet {
    rules: Vec<Rule>,
    /// Sheets it brings in (`@import`), and their media conditions.
    pub imports: Vec<(String, String)>,
}

impl Sheet {
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// What media queries ask about: the page's width (CSS pixels) and whether
/// the desktop is dark.
#[derive(Clone, Copy, Debug)]
pub struct Env {
    pub width: f32,
    pub height: f32,
    pub dark: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Display {
    None,
    Inline,
    Block,
    ListItem,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Transform {
    #[default]
    None,
    Upper,
    Lower,
    Capitalize,
}

/// An element's computed style (what Browser draws of it).
#[derive(Clone, Debug)]
pub struct Style {
    pub display: Display,
    /// It isn't drawn, nor anything in it (`display: none`, hidden, or
    /// text only for screen readers).
    pub hidden: bool,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    /// The text's size, in CSS pixels.
    pub size: f32,
    /// The page set the text's size (here or above), rather than the
    /// browser's defaults.
    pub sized: bool,
    /// The text's colour, if the page set one.
    pub color: Option<Rgb>,
    /// This element's own background colour, if it has one.
    pub background: Option<Rgb>,
    pub align: Align,
    pub underline: bool,
    pub strike: bool,
    /// Spaces and line breaks kept as they are.
    pub pre: bool,
    pub transform: Transform,
    /// No bullets or numbers (`list-style: none`).
    pub no_marker: bool,
    /// Its box (not inherited).
    pub boxes: Boxes,
    /// `visibility` (inherited, so a child may be visible again).
    visible: bool,
    vars: Rc<BTreeMap<String, String>>,
}

/// A length that may depend on what holds it.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    /// Of the width of what holds it.
    Percent(f32),
}

impl Length {
    /// In pixels, out of `whole`; `None` for auto.
    pub fn of(self, whole: f32) -> Option<f32> {
        match self {
            Length::Auto => None,
            Length::Px(px) => Some(px),
            Length::Percent(p) => Some(whole * p / 100.0),
        }
    }
}

/// How a box lays out what's in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Inline,
    Block,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    Table,
    Row,
    Cell,
    ListItem,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    Between,
    Around,
    Evenly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Cross {
    #[default]
    Stretch,
    Start,
    Center,
    End,
}

/// A grid's columns.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Columns {
    #[default]
    None,
    /// Each a length, or a share of what's left (`fr`, negative here).
    Tracks(Vec<f32>),
    /// As many as fit, each at least this wide (`repeat(auto-fill,
    /// minmax(200px, 1fr))`).
    Fill(f32),
}

/// An element's box: what `boxes` lays out.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Boxes {
    pub kind: Kind,
    /// Top, right, bottom, left.
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border: [f32; 4],
    pub border_color: Option<Rgb>,
    pub radius: f32,
    pub width: Length,
    pub min_width: Length,
    pub max_width: Length,
    pub height: Length,
    pub min_height: Length,
    /// Widths and heights include padding and border (`box-sizing:
    /// border-box`).
    pub border_box: bool,
    /// Flexbox: a row (or a column), wrapping, along and across.
    pub row: bool,
    pub wrap: bool,
    pub justify: Justify,
    pub cross: Cross,
    /// Between rows, and between columns.
    pub gap: (f32, f32),
    pub grow: f32,
    pub shrink: f32,
    pub basis: Length,
    pub columns: Columns,
    /// `position: absolute` or `fixed`.
    pub out_of_flow: bool,
}

impl Boxes {
    /// CSS's initial values: no margins or padding, sizes auto, a flex
    /// row whose items may shrink.
    pub fn initial() -> Boxes {
        Boxes { margin: [Length::Px(0.0); 4], padding: [Length::Px(0.0); 4], row: true, shrink: 1.0, ..Boxes::default() }
    }
}

impl Style {
    fn root() -> Style {
        Style {
            display: Display::Block,
            hidden: false,
            bold: false,
            italic: false,
            mono: false,
            size: 16.0,
            sized: false,
            color: None,
            background: None,
            align: Align::Start,
            underline: false,
            strike: false,
            pre: false,
            transform: Transform::None,
            no_marker: false,
            boxes: Boxes { kind: Kind::Block, ..Boxes::initial() },
            visible: true,
            vars: Rc::new(BTreeMap::new()),
        }
    }

    /// What an element starts with from its parent: inherited properties
    /// kept, the rest back to their initial values.
    fn inherit(parent: &Style) -> Style {
        Style { display: Display::Inline, hidden: false, background: None, boxes: Boxes::initial(), ..parent.clone() }
    }
}

/// Every element's style, by node.
#[derive(Default)]
pub struct Styles {
    by_node: Vec<Option<Style>>,
    /// The page has style sheets of its own (so it's drawn in its own
    /// colours, not Genesis's).
    pub styled: bool,
}

impl Styles {
    pub fn get(&self, id: NodeId) -> Option<&Style> {
        self.by_node.get(id).and_then(Option::as_ref)
    }
}

// Reading style sheets.

/// The text without its comments.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        match rest[at + 2..].find("*/") {
            Some(end) => rest = &rest[at + 2 + end + 2..],
            None => return out,
        }
        out.push(' ');
    }
    out.push_str(rest);
    out
}

/// Where the bracket or brace opening at `open` closes (skipping strings
/// and what's nested).
fn closing(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut at = open;
    while at < bytes.len() {
        let c = bytes[at];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if c == b'\\' => at += 1,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            },
        }
        at += 1;
    }
    None
}

/// Where the first of `stops` is, outside strings and brackets.
fn find_top(bytes: &[u8], from: usize, stops: &[u8]) -> Option<usize> {
    let mut at = from;
    let mut quote = None;
    let mut depth = 0usize;
    while at < bytes.len() {
        let c = bytes[at];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if c == b'\\' => at += 1,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                c if depth == 0 && stops.contains(&c) => return Some(at),
                _ => {}
            },
        }
        at += 1;
    }
    None
}

/// Reads a style sheet.
pub fn parse(text: &str) -> Sheet {
    let text = strip_comments(text);
    let mut sheet = Sheet::default();
    read_rules(&text, &mut sheet, &Rc::new(Vec::new()), 0);
    sheet
}

fn read_rules(text: &str, sheet: &mut Sheet, media: &Rc<Vec<String>>, depth: usize) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() && sheet.rules.len() < MAX_RULES {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b';') {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        let Some(stop) = find_top(bytes, at, b"{;}") else { break };
        if bytes[stop] == b'}' {
            // A stray brace: skip it.
            at = stop + 1;
            continue;
        }
        let prelude = text[at..stop].trim();
        if bytes[stop] == b';' {
            // An at-rule without a block (@import, @charset).
            if let Some(rest) = prelude.strip_prefix("@import") {
                let rest = rest.trim();
                let (address, conditions) = import_address(rest);
                if !address.is_empty() {
                    sheet.imports.push((address, conditions));
                }
            }
            at = stop + 1;
            continue;
        }
        let Some(end) = closing(bytes, stop) else { break };
        let body = &text[stop + 1..end];
        at = end + 1;
        if let Some(at_rule) = prelude.strip_prefix('@') {
            let name: String = at_rule.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>().to_ascii_lowercase();
            let condition = at_rule[name.len()..].trim();
            if depth >= MAX_NESTING {
                continue;
            }
            match name.as_str() {
                "media" => {
                    let mut inner = (**media).clone();
                    inner.push(condition.to_ascii_lowercase());
                    read_rules(body, sheet, &Rc::new(inner), depth + 1);
                }
                // Taken as holding: Genesis says it supports what it reads.
                "supports" | "layer" | "container" | "document" | "-moz-document" | "scope" | "starting-style" => read_rules(body, sheet, media, depth + 1),
                // Fonts, animations, pages: nothing Browser draws.
                _ => {}
            }
            continue;
        }
        let declarations = Rc::new(parse_declarations(body));
        if declarations.is_empty() {
            continue;
        }
        if let Some(selector) = Selector::parse_css(prelude) {
            for one in selector.split() {
                let specificity = one.specificity();
                let needs = one.ancestor_needs();
                sheet.rules.push(Rule { selector: one, needs, specificity, declarations: declarations.clone(), media: media.clone() });
            }
        }
    }
}

/// `url("a.css") screen` or `"a.css"`: the address, and media conditions.
fn import_address(text: &str) -> (String, String) {
    let text = text.trim();
    let (inside, rest) = if let Some(rest) = text.strip_prefix("url(") {
        match rest.find(')') {
            Some(end) => (&rest[..end], &rest[end + 1..]),
            None => return (String::new(), String::new()),
        }
    } else if text.starts_with(['"', '\'']) {
        let quote = text.as_bytes()[0] as char;
        match text[1..].find(quote) {
            Some(end) => (&text[..end + 2], &text[end + 2..]),
            None => return (String::new(), String::new()),
        }
    } else {
        return (String::new(), String::new());
    };
    (inside.trim().trim_matches(['"', '\'']).to_string(), rest.trim().trim_end_matches(';').to_string())
}

/// `color: red; margin: 0 !important`, as declarations. (Rules nested
/// inside, as CSS nesting allows, are skipped.)
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let end = find_top(bytes, at, b";{").unwrap_or(bytes.len());
        if end < bytes.len() && bytes[end] == b'{' {
            // A nested rule: skip it, and what came before it in this part.
            let close = closing(bytes, end).unwrap_or(bytes.len() - 1);
            at = close + 1;
            continue;
        }
        let part = text[at..end].trim();
        at = end + 1;
        let Some((name, value)) = part.split_once(':') else { continue };
        let name = name.trim();
        let name = if name.starts_with("--") { name.to_string() } else { name.to_ascii_lowercase() };
        let mut value = value.trim();
        let mut important = false;
        if let Some(bang) = value.rfind('!')
            && value[bang + 1..].trim().eq_ignore_ascii_case("important")
        {
            important = true;
            value = value[..bang].trim();
        }
        if !name.is_empty() {
            out.push(Declaration { name, value: value.to_string(), important });
        }
    }
    out
}

// Values.

const NAMED: &[(&str, Rgb)] = &[
    ("black", 0x000000), ("white", 0xFFFFFF), ("red", 0xFF0000), ("green", 0x008000), ("blue", 0x0000FF), ("yellow", 0xFFFF00),
    ("orange", 0xFFA500), ("purple", 0x800080), ("gray", 0x808080), ("grey", 0x808080), ("silver", 0xC0C0C0), ("maroon", 0x800000),
    ("navy", 0x000080), ("teal", 0x008080), ("olive", 0x808000), ("lime", 0x00FF00), ("aqua", 0x00FFFF), ("cyan", 0x00FFFF),
    ("fuchsia", 0xFF00FF), ("magenta", 0xFF00FF), ("pink", 0xFFC0CB), ("brown", 0xA52A2A), ("gold", 0xFFD700), ("indigo", 0x4B0082),
    ("violet", 0xEE82EE), ("crimson", 0xDC143C), ("coral", 0xFF7F50), ("salmon", 0xFA8072), ("tomato", 0xFF6347), ("orangered", 0xFF4500),
    ("darkred", 0x8B0000), ("darkgreen", 0x006400), ("darkblue", 0x00008B), ("darkgray", 0xA9A9A9), ("darkgrey", 0xA9A9A9),
    ("lightgray", 0xD3D3D3), ("lightgrey", 0xD3D3D3), ("dimgray", 0x696969), ("dimgrey", 0x696969), ("whitesmoke", 0xF5F5F5),
    ("gainsboro", 0xDCDCDC), ("beige", 0xF5F5DC), ("ivory", 0xFFFFF0), ("khaki", 0xF0E68C), ("lavender", 0xE6E6FA), ("linen", 0xFAF0E6),
    ("skyblue", 0x87CEEB), ("steelblue", 0x4682B4), ("royalblue", 0x4169E1), ("dodgerblue", 0x1E90FF), ("slategray", 0x708090),
    ("slategrey", 0x708090), ("seagreen", 0x2E8B57), ("forestgreen", 0x228B22), ("limegreen", 0x32CD32), ("tan", 0xD2B48C),
    ("chocolate", 0xD2691E), ("sienna", 0xA0522D), ("wheat", 0xF5DEB3), ("snow", 0xFFFAFA), ("aliceblue", 0xF0F8FF),
    ("ghostwhite", 0xF8F8FF), ("honeydew", 0xF0FFF0), ("mintcream", 0xF5FFFA), ("azure", 0xF0FFFF), ("lightblue", 0xADD8E6),
    ("lightgreen", 0x90EE90), ("lightyellow", 0xFFFFE0), ("darkorange", 0xFF8C00), ("deeppink", 0xFF1493), ("hotpink", 0xFF69B4),
    ("turquoise", 0x40E0D0), ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("midnightblue", 0x191970),
    ("cornflowerblue", 0x6495ED), ("firebrick", 0xB22222), ("goldenrod", 0xDAA520), ("rebeccapurple", 0x663399), ("orchid", 0xDA70D6),
    ("plum", 0xDDA0DD), ("lightpink", 0xFFB6C1), ("mistyrose", 0xFFE4E1), ("seashell", 0xFFF5EE), ("oldlace", 0xFDF5E6),
    ("floralwhite", 0xFFFAF0), ("cornsilk", 0xFFF8DC), ("lemonchiffon", 0xFFFACD), ("papayawhip", 0xFFEFD5), ("lightcyan", 0xE0FFFF),
    ("darkcyan", 0x008B8B), ("cadetblue", 0x5F9EA0), ("powderblue", 0xB0E0E6), ("lightsteelblue", 0xB0C4DE), ("darkviolet", 0x9400D3),
    ("darkmagenta", 0x8B008B), ("darkolivegreen", 0x556B2F), ("olivedrab", 0x6B8E23), ("yellowgreen", 0x9ACD32), ("springgreen", 0x00FF7F),
    ("mediumseagreen", 0x3CB371), ("lightslategray", 0x778899), ("lightslategrey", 0x778899), ("darkgoldenrod", 0xB8860B),
    ("peru", 0xCD853F), ("rosybrown", 0xBC8F8F), ("indianred", 0xCD5C5C), ("lightcoral", 0xF08080), ("darksalmon", 0xE9967A),
    ("lightsalmon", 0xFFA07A), ("sandybrown", 0xF4A460), ("burlywood", 0xDEB887), ("navajowhite", 0xFFDEAD), ("bisque", 0xFFE4C4),
    ("moccasin", 0xFFE4B5), ("peachpuff", 0xFFDAB9), ("thistle", 0xD8BFD8), ("mediumpurple", 0x9370DB), ("slateblue", 0x6A5ACD),
    ("darkslateblue", 0x483D8B), ("mediumblue", 0x0000CD), ("deepskyblue", 0x00BFFF), ("lightskyblue", 0x87CEFA), ("teal", 0x008080),
];

/// A colour and how opaque it is (0 to 1).
fn color(text: &str, current: Option<Rgb>) -> Option<(Rgb, f32)> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        let digit = |i: usize| u32::from_str_radix(&hex[i..i + 1], 16).ok();
        let pair = |i: usize| u32::from_str_radix(&hex[i..i + 2], 16).ok();
        return match hex.len() {
            3 | 4 => {
                let (r, g, b) = (digit(0)? * 17, digit(1)? * 17, digit(2)? * 17);
                let alpha = if hex.len() == 4 { digit(3)? as f32 * 17.0 / 255.0 } else { 1.0 };
                Some((r << 16 | g << 8 | b, alpha))
            }
            6 | 8 => {
                let alpha = if hex.len() == 8 { pair(6)? as f32 / 255.0 } else { 1.0 };
                Some((pair(0)? << 16 | pair(2)? << 8 | pair(4)?, alpha))
            }
            _ => None,
        };
    }
    if let Some(open) = text.find('(') {
        let function = text[..open].trim();
        let inside = text[open + 1..].trim_end_matches(')');
        let parts: Vec<&str> = inside.split([',', ' ', '/']).map(str::trim).filter(|p| !p.is_empty()).collect();
        let number = |p: &str| -> Option<f32> {
            match p.strip_suffix('%') {
                Some(n) => n.parse::<f32>().ok().map(|v| v / 100.0),
                None => p.trim_end_matches("deg").parse::<f32>().ok(),
            }
        };
        let alpha = parts.get(3).and_then(|p| number(p)).unwrap_or(1.0).clamp(0.0, 1.0);
        return match function {
            "rgb" | "rgba" if parts.len() >= 3 => {
                let channel = |p: &str| -> Option<u32> {
                    let v = match p.strip_suffix('%') {
                        Some(n) => n.parse::<f32>().ok()? * 2.55,
                        None => p.parse::<f32>().ok()?,
                    };
                    Some(v.clamp(0.0, 255.0) as u32)
                };
                Some((channel(parts[0])? << 16 | channel(parts[1])? << 8 | channel(parts[2])?, alpha))
            }
            "hsl" | "hsla" if parts.len() >= 3 => {
                let h = parts[0].trim_end_matches("deg").parse::<f32>().ok()?;
                let s = number(parts[1])?.clamp(0.0, 1.0);
                let l = number(parts[2])?.clamp(0.0, 1.0);
                Some((hsl(h, s, l), alpha))
            }
            _ => None,
        };
    }
    match text.as_str() {
        "transparent" => Some((0, 0.0)),
        "currentcolor" => current.map(|c| (c, 1.0)),
        name => NAMED.iter().find(|(n, _)| *n == name).map(|&(_, c)| (c, 1.0)),
    }
}

fn hsl(h: f32, s: f32, l: f32) -> Rgb {
    let h = ((h % 360.0) + 360.0) % 360.0 / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((((v + m) * 255.0) + 0.5).max(0.0) as i32).clamp(0, 255) as u32;
    to(r) << 16 | to(g) << 8 | to(b)
}

/// A length in CSS pixels (`em` from `size`, `rem` from `root`).
fn length(text: &str, size: f32, root: f32) -> Option<f32> {
    let text = text.trim().to_ascii_lowercase();
    if text == "0" {
        return Some(0.0);
    }
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f32 = number.parse().ok()?;
    Some(match unit {
        "px" | "" => number,
        "em" => number * size,
        "rem" => number * root,
        "%" => number * size / 100.0,
        "pt" => number * 4.0 / 3.0,
        "pc" => number * 16.0,
        "in" => number * 96.0,
        "cm" => number * 96.0 / 2.54,
        "mm" => number * 96.0 / 25.4,
        "ex" | "ch" => number * size / 2.0,
        "vw" => number * 10.0,
        "vh" => number * 7.0,
        _ => return None,
    })
}

fn font_size(text: &str, parent: f32, root: f32) -> Option<f32> {
    Some(match text.trim().to_ascii_lowercase().as_str() {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        other => length(other, parent, root)?,
    })
}

/// `var(--name, fallback)` replaced by the custom property's value.
fn substitute(value: &str, vars: &BTreeMap<String, String>, depth: usize) -> Option<String> {
    let Some(at) = value.find("var(") else { return Some(value.to_string()) };
    if depth > MAX_NESTING {
        return None;
    }
    let bytes = value.as_bytes();
    let open = at + 3;
    let close = closing(bytes, open)?;
    let inside = &value[open + 1..close];
    let (name, fallback) = match find_top(inside.as_bytes(), 0, b",") {
        Some(comma) => (inside[..comma].trim(), Some(inside[comma + 1..].trim())),
        None => (inside.trim(), None),
    };
    let replacement = match vars.get(name) {
        Some(found) => substitute(found, vars, depth + 1)?,
        None => substitute(fallback?, vars, depth + 1)?,
    };
    let rest = substitute(&value[close + 1..], vars, depth + 1)?;
    Some(format!("{}{replacement}{rest}", &value[..at]))
}

// Media queries.

/// Whether a media query list holds for `env`.
pub fn media_matches(text: &str, env: &Env) -> bool {
    let text = text.trim().to_ascii_lowercase();
    if text.is_empty() {
        return true;
    }
    text.split(',').any(|query| query_matches(query.trim(), env))
}

fn query_matches(query: &str, env: &Env) -> bool {
    let (negate, query) = match query.strip_prefix("not ") {
        Some(rest) => (true, rest.trim()),
        None => (false, query.strip_prefix("only ").unwrap_or(query).trim()),
    };
    let holds = query.split(" and ").all(|part| {
        let part = part.trim();
        match part {
            "all" | "screen" => true,
            "print" | "speech" | "tv" | "handheld" | "projection" => false,
            _ if part.starts_with('(') => feature(part.trim_start_matches('(').trim_end_matches(')').trim(), env),
            _ => false,
        }
    });
    holds != negate
}

fn feature(text: &str, env: &Env) -> bool {
    let feature = text;
    let px = |v: &str| length(v, 16.0, 16.0);
    if let Some((name, value)) = feature.split_once(':') {
        let (name, value) = (name.trim(), value.trim());
        return match name {
            "min-width" => px(value).is_some_and(|v| env.width >= v),
            "max-width" => px(value).is_some_and(|v| env.width <= v),
            "width" => px(value).is_some_and(|v| env.width == v),
            "min-height" => px(value).is_some_and(|v| env.height >= v),
            "max-height" => px(value).is_some_and(|v| env.height <= v),
            "prefers-color-scheme" => (value == "dark") == env.dark,
            "orientation" => (value == "landscape") == (env.width >= env.height),
            "hover" | "any-hover" => value == "hover",
            "pointer" | "any-pointer" => value == "fine",
            "prefers-reduced-motion" | "prefers-reduced-transparency" | "prefers-contrast" => value == "no-preference",
            "scripting" => value == "enabled",
            "display-mode" => value == "browser",
            "-webkit-min-device-pixel-ratio" | "min-resolution" | "min-device-pixel-ratio" => value.trim_end_matches("dppx").trim_end_matches('x').parse::<f32>().is_ok_and(|v| v <= 1.0),
            _ => false,
        };
    }
    // Range syntax: (width >= 600px), (400px <= width < 1200px).
    if let Some(result) = range(feature, env) {
        return result;
    }
    matches!(feature, "color" | "hover" | "pointer" | "grid")
}

/// A range test, `(width >= 600px)` or `(400px <= width < 1200px)`, if
/// that's what `feature` is.
fn range(feature: &str, env: &Env) -> Option<bool> {
    let mut parts = Vec::new();
    let mut operators = Vec::new();
    let mut rest = feature;
    loop {
        let next = ["<=", ">=", "<", ">", "="].iter().filter_map(|op| rest.find(op).map(|at| (at, *op))).min_by_key(|(at, op)| (*at, core::cmp::Reverse(op.len())));
        match next {
            Some((at, op)) => {
                parts.push(rest[..at].trim());
                operators.push(op);
                rest = &rest[at + op.len()..];
            }
            None => {
                parts.push(rest.trim());
                break;
            }
        }
    }
    if operators.is_empty() {
        return None;
    }
    let value = |part: &str| match part {
        "width" => Some(env.width),
        "height" => Some(env.height),
        other => length(other, 16.0, 16.0),
    };
    let mut holds = true;
    for (i, op) in operators.iter().enumerate() {
        let (a, b) = (value(parts[i])?, value(parts[i + 1])?);
        holds &= match *op {
            "<=" => a <= b,
            ">=" => a >= b,
            "<" => a < b,
            ">" => a > b,
            _ => a == b,
        };
    }
    Some(holds)
}

// The cascade.

/// The browser's own defaults for an element (its style sheet, in
/// effect).
fn defaults(style: &mut Style, tree: &Tree, node: NodeId, name: &str) {
    const BLOCK: &[&str] = &[
        "address", "article", "aside", "blockquote", "body", "center", "dd", "details", "dialog", "div", "dl", "dt", "fieldset", "figcaption",
        "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "html", "main", "nav", "ol", "p", "pre", "section",
        "summary", "table", "tbody", "thead", "tfoot", "tr", "ul", "caption", "legend", "menu", "hgroup", "search", "listing", "xmp", "plaintext",
    ];
    const NONE: &[&str] = &["head", "script", "style", "title", "meta", "link", "template", "noscript", "base", "datalist", "param"];
    style.display = if NONE.contains(&name) || tree.attribute(node, "hidden").is_some() {
        Display::None
    } else if name == "li" {
        Display::ListItem
    } else if BLOCK.contains(&name) {
        Display::Block
    } else {
        Display::Inline
    };
    match name {
        "th" => {
            style.bold = true;
            style.align = Align::Center;
        }
        "b" | "strong" | "dt" | "summary" => style.bold = true,
        "i" | "em" | "cite" | "var" | "dfn" | "address" => style.italic = true,
        "code" | "kbd" | "samp" | "tt" => style.mono = true,
        "pre" | "listing" | "xmp" | "plaintext" => {
            style.mono = true;
            style.pre = true;
        }
        "u" | "ins" => style.underline = true,
        "s" | "strike" | "del" => style.strike = true,
        "center" => style.align = Align::Center,
        "small" | "sub" | "sup" => style.size /= 1.2,
        "big" => style.size *= 1.2,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            style.bold = true;
            style.size *= [2.0, 1.5, 1.17, 1.0, 0.83, 0.67][(name.as_bytes()[1] - b'1') as usize];
        }
        _ => {}
    }
    // Boxes, as browsers' own style sheets have them.
    let em = |n: f32| Length::Px(n * style.size);
    style.boxes.kind = match style.display {
        Display::None => Kind::None,
        Display::ListItem => Kind::ListItem,
        Display::Block => match name {
            "table" => Kind::Table,
            "tr" => Kind::Row,
            _ => Kind::Block,
        },
        Display::Inline => match name {
            "td" | "th" => Kind::Cell,
            "img" | "input" | "button" | "select" | "textarea" | "video" | "iframe" | "canvas" | "svg" => Kind::InlineBlock,
            _ => Kind::Inline,
        },
    };
    let boxes = &mut style.boxes;
    let vertical = |boxes: &mut Boxes, value: Length| {
        boxes.margin[0] = value;
        boxes.margin[2] = value;
    };
    match name {
        "body" => boxes.margin = [Length::Px(8.0); 4],
        "p" | "dl" | "pre" | "listing" | "xmp" => vertical(boxes, em(1.0)),
        "ul" | "ol" | "menu" => {
            vertical(boxes, em(1.0));
            boxes.padding[3] = Length::Px(40.0);
        }
        "blockquote" | "figure" => {
            vertical(boxes, em(1.0));
            boxes.margin[1] = Length::Px(40.0);
            boxes.margin[3] = Length::Px(40.0);
        }
        "dd" => boxes.margin[3] = Length::Px(40.0),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => vertical(boxes, em([0.67, 0.83, 1.0, 1.33, 1.67, 2.33][(name.as_bytes()[1] - b'1') as usize])),
        "hr" => {
            boxes.margin = [em(0.5), Length::Auto, em(0.5), Length::Auto];
            boxes.border = [1.0; 4];
            boxes.border_color = Some(0xC0C0C0);
        }
        "td" | "th" => boxes.padding = [Length::Px(1.0); 4],
        "fieldset" => {
            boxes.margin = [Length::Px(0.0), Length::Px(2.0), Length::Px(0.0), Length::Px(2.0)];
            boxes.padding = [em(0.35), em(0.75), em(0.625), em(0.75)];
            boxes.border = [2.0; 4];
            boxes.border_color = Some(0xC0C0C0);
        }
        _ => {}
    }
    presentational(style, tree, node, name);
}

/// What old HTML says with attributes, which browsers still honour (as
/// the least of style rules): `bgcolor`, `width`, `height`, `align`,
/// `cellpadding`, a table's `border`, `<font color size>`, `<body text>`.
/// (Tables don't take the text alignment around them, as in browsers'
/// quirks mode.)
fn presentational(style: &mut Style, tree: &Tree, node: NodeId, name: &str) {
    let attribute = |key: &str| tree.attribute(node, key);
    if name == "table" {
        style.align = Align::Start;
    }
    if let Some((rgb, _)) = attribute("bgcolor").and_then(|v| color(v, None)) {
        style.background = Some(rgb);
    }
    if name == "body"
        && let Some((rgb, _)) = attribute("text").and_then(|v| color(v, None))
    {
        style.color = Some(rgb);
    }
    if name == "font" {
        if let Some((rgb, _)) = attribute("color").and_then(|v| color(v, None)) {
            style.color = Some(rgb);
        }
        if let Some(size) = attribute("size") {
            let size = size.trim();
            let base: i32 = 3;
            let n = match size.as_bytes().first() {
                Some(b'+') => base + size[1..].parse::<i32>().unwrap_or(0),
                Some(b'-') => base - size[1..].parse::<i32>().unwrap_or(0),
                _ => size.parse().unwrap_or(base),
            };
            style.size = [10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0][(n.clamp(1, 7) - 1) as usize];
            style.sized = true;
        }
    }
    if let Some(align) = attribute("align").map(|a| a.trim().to_ascii_lowercase()) {
        match name {
            "table" if align == "center" => {
                style.boxes.margin[1] = Length::Auto;
                style.boxes.margin[3] = Length::Auto;
            }
            "td" | "th" | "tr" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" | "thead" | "tbody" | "tfoot" => {
                style.align = match align.as_str() {
                    "center" | "middle" => Align::Center,
                    "right" => Align::End,
                    _ => Align::Start,
                };
            }
            _ => {}
        }
    }
    let size = |value: &str| -> Option<Length> {
        let value = value.trim();
        match value.strip_suffix('%') {
            Some(p) => p.trim().parse().ok().map(Length::Percent),
            None => value.trim_end_matches("px").parse::<f32>().ok().map(Length::Px),
        }
    };
    if matches!(name, "table" | "td" | "th" | "col" | "hr" | "iframe")
        && let Some(width) = attribute("width").and_then(size)
    {
        style.boxes.width = width;
    }
    if matches!(name, "table" | "td" | "th" | "tr")
        && let Some(Length::Px(height)) = attribute("height").and_then(size)
    {
        style.boxes.height = Length::Px(height);
    }
    // Cells take their table's cellpadding and border.
    if matches!(name, "td" | "th") {
        let mut table = tree.parent(node);
        while let Some(t) = table {
            if tree.name(t) == Some("table") {
                break;
            }
            table = tree.parent(t);
        }
        if let Some(table) = table {
            if let Some(padding) = tree.attribute(table, "cellpadding").and_then(|p| p.trim().parse::<f32>().ok()) {
                style.boxes.padding = [Length::Px(padding); 4];
            }
            if tree.attribute(table, "border").and_then(|b| b.trim().parse::<f32>().ok()).is_some_and(|b| b > 0.0) {
                style.boxes.border = [1.0; 4];
                style.boxes.border_color = Some(0x808080);
            }
        }
    }
    if name == "table"
        && let Some(border) = attribute("border").and_then(|b| b.trim().parse::<f32>().ok())
        && border > 0.0
    {
        style.boxes.border = [border; 4];
        style.boxes.border_color = Some(0x808080);
    }
}

/// A box length: `auto`, a percentage, or a length.
fn box_length(text: &str, size: f32, root: f32) -> Option<Length> {
    let text = text.trim();
    match text {
        "auto" | "none" | "initial" | "fit-content" | "max-content" | "min-content" => Some(Length::Auto),
        _ => match text.strip_suffix('%') {
            Some(percent) => percent.trim().parse().ok().map(Length::Percent),
            None => length(text, size, root).map(Length::Px),
        },
    }
}

/// One to four lengths, as the shorthands give them: top, right, bottom,
/// left.
fn four(value: &str, size: f32, root: f32) -> Option<[Length; 4]> {
    let parts: Vec<Length> = split_values(value).into_iter().map(|p| box_length(p, size, root)).collect::<Option<Vec<_>>>()?;
    Some(match parts.as_slice() {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d, ..] => [*a, *b, *c, *d],
        [] => return None,
    })
}

/// A border shorthand (`1px solid #ccc`): its width (0 for none) and
/// colour.
fn border(value: &str, size: f32, root: f32, current: Option<Rgb>) -> (Option<f32>, Option<Rgb>) {
    let mut width = None;
    let mut colour = None;
    for part in split_values(value) {
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "none" | "hidden" => width = Some(0.0),
            "thin" => width = Some(1.0),
            "medium" => width = Some(3.0),
            "thick" => width = Some(5.0),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
                width = width.or(Some(3.0));
            }
            _ => {
                if let Some(px) = length(&lower, size, root) {
                    width = Some(px);
                } else if let Some((rgb, alpha)) = color(part, current)
                    && alpha > 0.2
                {
                    colour = Some(rgb);
                }
            }
        }
    }
    (width, colour)
}

/// A grid's columns, from `grid-template-columns`.
fn columns(value: &str, size: f32, root: f32) -> Columns {
    let lower = value.trim().to_ascii_lowercase();
    if let Some(inside) = lower.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')')) {
        let Some((count, track)) = inside.split_once(',') else { return Columns::None };
        let count = count.trim();
        if count == "auto-fill" || count == "auto-fit" {
            // minmax(200px, 1fr): at least 200 pixels each.
            let least = track.trim().strip_prefix("minmax(").and_then(|r| r.split(',').next()).and_then(|t| length(t.trim(), size, root));
            return least.map_or(Columns::None, Columns::Fill);
        }
        let Ok(count) = count.parse::<usize>() else { return Columns::None };
        let one = track_size(track.trim(), size, root);
        return Columns::Tracks(vec![one; count.min(24)]);
    }
    let tracks: Vec<f32> = split_values(&lower).into_iter().filter(|p| !p.starts_with('[')).map(|p| track_size(p, size, root)).collect();
    if tracks.is_empty() { Columns::None } else { Columns::Tracks(tracks) }
}

/// A grid track: a length, or a share of what's left (negative: `2fr` is
/// -2, `auto` -1).
fn track_size(track: &str, size: f32, root: f32) -> f32 {
    if let Some(fr) = track.strip_suffix("fr") {
        return -fr.trim().parse::<f32>().unwrap_or(1.0);
    }
    if let Some(inside) = track.strip_prefix("minmax(").and_then(|r| r.strip_suffix(')')) {
        let (low, high) = inside.split_once(',').unwrap_or((inside, inside));
        let high = high.trim();
        return if high.ends_with("fr") { track_size(high, size, root) } else { track_size(low.trim(), size, root) };
    }
    length(track, size, root).unwrap_or(-1.0)
}

/// Box properties: margins, padding, borders, sizes, flexbox and grid.
fn apply_box(style: &mut Style, name: &str, value: &str, lower: &str, context: &Context) {
    let (size, root) = (style.size, context.root_size);
    let one = |v: &str| box_length(v, size, root);
    let current = style.color;
    let boxes = &mut style.boxes;
    let side = |n: &str| match n {
        "top" | "block-start" => Some(0),
        "right" | "inline-end" => Some(1),
        "bottom" | "block-end" => Some(2),
        "left" | "inline-start" => Some(3),
        _ => None,
    };
    match name {
        "display" => {
            let mut words = lower.split_whitespace();
            boxes.kind = match (words.next().unwrap_or(""), words.next()) {
                ("none", _) => Kind::None,
                ("inline", Some("flex")) | ("inline-flex", _) => Kind::InlineFlex,
                ("inline", Some("block")) | ("inline-block" | "inline-grid" | "inline-table", _) => Kind::InlineBlock,
                ("flex" | "-webkit-box" | "-ms-flexbox", _) => Kind::Flex,
                ("grid", _) => Kind::Grid,
                ("table", _) => Kind::Table,
                ("table-row", _) => Kind::Row,
                ("table-cell", _) => Kind::Cell,
                ("list-item", _) => Kind::ListItem,
                ("inline" | "contents" | "ruby", _) => Kind::Inline,
                _ => Kind::Block,
            };
        }
        "margin" => {
            if let Some(all) = four(value, size, root) {
                boxes.margin = all;
            }
        }
        "padding" => {
            if let Some(all) = four(value, size, root) {
                boxes.padding = all;
            }
        }
        "margin-inline" | "padding-inline" | "margin-block" | "padding-block" => {
            let parts: Vec<Length> = split_values(value).into_iter().filter_map(one).collect();
            let (first, second) = match parts.as_slice() {
                [a] => (*a, *a),
                [a, b, ..] => (*a, *b),
                [] => return,
            };
            let list = if name.starts_with("margin") { &mut boxes.margin } else { &mut boxes.padding };
            if name.ends_with("inline") {
                list[3] = first;
                list[1] = second;
            } else {
                list[0] = first;
                list[2] = second;
            }
        }
        "border" => {
            let (width, colour) = border(value, size, root, current);
            boxes.border = [width.unwrap_or(0.0); 4];
            boxes.border_color = colour.or(current);
        }
        "border-width" => {
            if let Some(all) = four(value, size, root) {
                boxes.border = all.map(|l| l.of(0.0).unwrap_or(0.0));
            }
        }
        "border-color" => {
            if let Some(first) = split_values(value).first()
                && let Some((rgb, _)) = color(first, current)
            {
                boxes.border_color = Some(rgb);
            }
        }
        "border-style" => {
            if matches!(lower, "none" | "hidden") {
                boxes.border = [0.0; 4];
            }
        }
        "border-radius" => {
            if let Some(px) = split_values(value).first().and_then(|first| length(first, size, root)) {
                boxes.radius = px;
            }
        }
        "width" => boxes.width = one(value).unwrap_or(boxes.width),
        "min-width" => boxes.min_width = one(value).unwrap_or(boxes.min_width),
        "max-width" => boxes.max_width = one(value).unwrap_or(boxes.max_width),
        "height" => boxes.height = one(value).unwrap_or(boxes.height),
        "min-height" => boxes.min_height = one(value).unwrap_or(boxes.min_height),
        "inline-size" => boxes.width = one(value).unwrap_or(boxes.width),
        "max-inline-size" => boxes.max_width = one(value).unwrap_or(boxes.max_width),
        "box-sizing" => boxes.border_box = lower == "border-box",
        "flex-direction" => boxes.row = lower.starts_with("row"),
        "flex-wrap" => boxes.wrap = lower.starts_with("wrap"),
        "flex-flow" => {
            for part in lower.split_whitespace() {
                match part {
                    "row" | "row-reverse" => boxes.row = true,
                    "column" | "column-reverse" => boxes.row = false,
                    "wrap" | "wrap-reverse" => boxes.wrap = true,
                    "nowrap" => boxes.wrap = false,
                    _ => {}
                }
            }
        }
        "justify-content" => {
            boxes.justify = match lower.trim_start_matches("safe ").trim_start_matches("unsafe ") {
                "center" => Justify::Center,
                "flex-end" | "end" | "right" => Justify::End,
                "space-between" => Justify::Between,
                "space-around" => Justify::Around,
                "space-evenly" => Justify::Evenly,
                _ => Justify::Start,
            }
        }
        "align-items" => {
            boxes.cross = match lower {
                "center" => Cross::Center,
                "flex-start" | "start" | "self-start" | "baseline" | "first baseline" => Cross::Start,
                "flex-end" | "end" | "self-end" => Cross::End,
                _ => Cross::Stretch,
            }
        }
        "gap" | "grid-gap" => {
            let parts: Vec<f32> = split_values(value).into_iter().filter_map(|p| length(p, size, root)).collect();
            boxes.gap = match parts.as_slice() {
                [a] => (*a, *a),
                [a, b, ..] => (*a, *b),
                [] => boxes.gap,
            };
        }
        "row-gap" | "grid-row-gap" => boxes.gap.0 = length(lower, size, root).unwrap_or(boxes.gap.0),
        "column-gap" | "grid-column-gap" => boxes.gap.1 = length(lower, size, root).unwrap_or(boxes.gap.1),
        "flex" => match lower {
            "none" => (boxes.grow, boxes.shrink, boxes.basis) = (0.0, 0.0, Length::Auto),
            "auto" => (boxes.grow, boxes.shrink, boxes.basis) = (1.0, 1.0, Length::Auto),
            _ => {
                let parts = split_values(lower);
                let mut numbers = parts.iter().filter_map(|p| p.parse::<f32>().ok());
                boxes.grow = numbers.next().unwrap_or(1.0);
                boxes.shrink = numbers.next().unwrap_or(1.0);
                boxes.basis = parts.iter().filter(|p| p.parse::<f32>().is_err()).find_map(|p| one(p)).unwrap_or(Length::Px(0.0));
            }
        },
        "flex-grow" => boxes.grow = lower.parse().unwrap_or(boxes.grow),
        "flex-shrink" => boxes.shrink = lower.parse().unwrap_or(boxes.shrink),
        "flex-basis" => boxes.basis = one(value).unwrap_or(boxes.basis),
        "grid-template-columns" => boxes.columns = columns(value, size, root),
        "position" => boxes.out_of_flow = lower == "absolute" || lower == "fixed",
        _ => {
            // margin-top, padding-left, border-bottom, border-top-width...
            let (prefix, rest) = name.split_once('-').unwrap_or((name, ""));
            let rest = rest.trim_start_matches("inline-").trim_start_matches("block-");
            let rest_side = rest.split('-').next().unwrap_or("");
            let Some(index) = side(rest).or_else(|| side(rest_side)).or_else(|| side(name.split('-').nth(1).unwrap_or(""))) else { return };
            match prefix {
                "margin" => {
                    if let Some(l) = one(value) {
                        boxes.margin[index] = l;
                    }
                }
                "padding" => {
                    if let Some(l) = one(value) {
                        boxes.padding[index] = l;
                    }
                }
                "border" if rest.ends_with("-width") => boxes.border[index] = length(lower, size, root).unwrap_or(boxes.border[index]),
                "border" if rest.ends_with("-color") => {
                    if let Some((rgb, _)) = color(value, current) {
                        boxes.border_color = Some(rgb);
                    }
                }
                "border" if !rest.contains("radius") && !rest.ends_with("-style") => {
                    let (width, colour) = border(value, size, root, current);
                    boxes.border[index] = width.unwrap_or(0.0);
                    if colour.is_some() {
                        boxes.border_color = colour;
                    }
                }
                _ => {}
            }
        }
    }
}

/// What a declaration's value needs from around it.
struct Context<'a> {
    parent: &'a Style,
    root_size: f32,
}

/// Values worked out from several declarations, to see if an element is
/// text meant only for screen readers.
#[derive(Default)]
struct Hiding {
    positioned: bool,
    tiny: bool,
    clipped: bool,
    far: bool,
    transparent: bool,
}

fn apply(style: &mut Style, hiding: &mut Hiding, declaration: &Declaration, context: &Context) {
    let name = declaration.name.as_str();
    if name.starts_with("--") {
        Rc::make_mut(&mut style.vars).insert(declaration.name.clone(), declaration.value.clone());
        return;
    }
    let value = if declaration.value.contains("var(") {
        match substitute(&declaration.value, &style.vars, 0) {
            Some(value) => value,
            None => return,
        }
    } else {
        declaration.value.clone()
    };
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let parent = context.parent;
    if !matches!(lower.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer") {
        apply_box(style, name, value, &lower, context);
    }
    if lower == "inherit" {
        match name {
            "display" => style.display = parent.display,
            "background" | "background-color" => style.background = parent.background,
            _ => {}
        }
        return;
    }
    if matches!(lower.as_str(), "initial" | "unset" | "revert" | "revert-layer") {
        return;
    }
    match name {
        "display" => {
            style.display = match lower.split_whitespace().next().unwrap_or("") {
                "none" => Display::None,
                "list-item" => Display::ListItem,
                "inline" | "inline-block" | "inline-flex" | "inline-grid" | "inline-table" | "contents" | "ruby" | "-webkit-inline-box" => Display::Inline,
                _ => Display::Block,
            }
        }
        "visibility" => style.visible = lower == "visible",
        "color" => {
            if let Some((rgb, alpha)) = color(value, parent.color)
                && alpha > 0.3
            {
                style.color = Some(rgb);
            }
        }
        "background-color" | "background" => {
            if lower == "none" || lower == "transparent" {
                style.background = None;
                return;
            }
            // In the shorthand, whichever part is a colour.
            let colour = if name == "background" {
                split_values(value).into_iter().rev().find_map(|part| color(part, style.color))
            } else {
                color(value, style.color)
            };
            if let Some((rgb, alpha)) = colour {
                style.background = (alpha >= 0.5).then_some(rgb);
            }
        }
        "font-weight" => {
            style.bold = match lower.as_str() {
                "bold" | "bolder" => true,
                "normal" | "lighter" => false,
                n => n.parse::<u32>().map_or(style.bold, |w| w >= 600),
            }
        }
        "font-style" => style.italic = lower.starts_with("italic") || lower.starts_with("oblique"),
        "font-family" => style.mono = lower.contains("mono") || lower.contains("courier") || lower.contains("consolas"),
        "font-size" => {
            if let Some(size) = font_size(&lower, parent.size, context.root_size) {
                style.size = size;
                style.sized = true;
                if size < 1.0 {
                    hiding.transparent = true;
                }
            }
        }
        "font" => {
            // The shorthand: style, weight, size(/line height), family.
            style.bold = false;
            style.italic = false;
            for part in lower.split_whitespace() {
                match part {
                    "italic" | "oblique" => style.italic = true,
                    "bold" | "bolder" => style.bold = true,
                    _ if part.parse::<u32>().is_ok_and(|w| (100..=900).contains(&w)) => style.bold = part.parse::<u32>().is_ok_and(|w| w >= 600),
                    _ => {
                        let size = part.split('/').next().unwrap_or("");
                        if let Some(px) = font_size(size, parent.size, context.root_size).filter(|_| size.starts_with(|c: char| c.is_ascii_digit() || c == '.')) {
                            style.size = px;
                            style.sized = true;
                        }
                    }
                }
            }
            style.mono = lower.contains("mono") || lower.contains("courier");
        }
        "text-align" => {
            style.align = match lower.as_str() {
                "center" | "-webkit-center" | "-moz-center" => Align::Center,
                "right" | "end" | "-webkit-right" => Align::End,
                _ => Align::Start,
            }
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = lower.contains("underline");
            style.strike = lower.contains("line-through");
        }
        "white-space" | "white-space-collapse" => style.pre = matches!(lower.as_str(), "pre" | "pre-wrap" | "break-spaces" | "preserve"),
        "text-transform" => {
            style.transform = match lower.as_str() {
                "uppercase" => Transform::Upper,
                "lowercase" => Transform::Lower,
                "capitalize" => Transform::Capitalize,
                _ => Transform::None,
            }
        }
        "list-style" | "list-style-type" => style.no_marker = lower.split_whitespace().any(|w| w == "none"),
        "position" => hiding.positioned = lower == "absolute" || lower == "fixed",
        "width" | "height" | "max-width" | "max-height" => {
            if length(&lower, style.size, context.root_size).is_some_and(|v| v <= 1.0) {
                hiding.tiny = true;
            }
        }
        "clip" => hiding.clipped = lower.starts_with("rect(0") || lower.starts_with("rect(1px"),
        "clip-path" => hiding.clipped = lower.starts_with("inset(50%") || lower.starts_with("inset(100%") || lower == "circle(0)",
        "left" | "top" | "text-indent" | "margin-left" => {
            if length(&lower, style.size, context.root_size).is_some_and(|v| v <= -999.0) {
                hiding.far = true;
            }
        }
        _ => {}
    }
}

/// A value's parts, split at spaces outside brackets.
fn split_values(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let end = find_top(bytes, at, b" \t\n").unwrap_or(bytes.len());
        if end > at {
            parts.push(&value[at..end]);
        }
        at = end + 1;
    }
    parts
}

/// The style sheets a page uses, in order: those in `<style>`s (read
/// here), and the ones its `<link rel=stylesheet>`s give the address of
/// (fetched by the browser and given in `linked`, by their element).
fn sheets<'a>(tree: &Tree, linked: &'a [(NodeId, Sheet)], env: &Env) -> Vec<SheetRef<'a>> {
    let mut found = Vec::new();
    for node in tree.descendants(DOCUMENT) {
        match tree.name(node) {
            Some("style") => {
                let media = tree.attribute(node, "media").unwrap_or("");
                let kind = tree.attribute(node, "type").unwrap_or("text/css");
                if media_matches(media, env) && kind.eq_ignore_ascii_case("text/css") {
                    found.push(SheetRef::Own(parse(&tree.text_content(node))));
                }
            }
            Some("link") => {
                for (_, sheet) in linked.iter().filter(|(n, _)| *n == node) {
                    found.push(SheetRef::Linked(sheet));
                }
            }
            _ => {}
        }
    }
    found
}

enum SheetRef<'a> {
    Own(Sheet),
    Linked(&'a Sheet),
}

impl SheetRef<'_> {
    fn sheet(&self) -> &Sheet {
        match self {
            SheetRef::Own(sheet) => sheet,
            SheetRef::Linked(sheet) => sheet,
        }
    }
}

/// The `<link rel=stylesheet>`s whose sheets the browser should fetch:
/// their elements and addresses (as written), if their media holds.
pub fn links(tree: &Tree, env: &Env) -> Vec<(NodeId, String)> {
    tree.by_name(DOCUMENT, "link")
        .into_iter()
        .filter(|&node| {
            let rel = tree.attribute(node, "rel").unwrap_or("").to_ascii_lowercase();
            rel.split_whitespace().any(|r| r == "stylesheet") && !rel.contains("alternate") && media_matches(tree.attribute(node, "media").unwrap_or(""), env)
        })
        .filter_map(|node| tree.attribute(node, "href").map(|href| (node, href.to_string())))
        .collect()
}

/// An element's id and classes, as the cascade counts them (0 for an id,
/// 1 for a class).
fn features(attributes: &[(String, String)]) -> Vec<(u8, &str)> {
    let mut list = Vec::new();
    for (key, value) in attributes {
        match key.as_str() {
            "id" => list.push((0, value.as_str())),
            "class" => list.extend(value.split_whitespace().map(|c| (1u8, c))),
            _ => {}
        }
    }
    list
}

/// Works out every element's style, from the browser's defaults, the
/// page's style sheets (those in `<style>`s, and `linked`, the fetched
/// ones), and `style` attributes.
pub fn compute(tree: &Tree, linked: &[(NodeId, Sheet)], env: &Env) -> Styles {
    let sheets = sheets(tree, linked, env);
    let styled = !sheets.is_empty();
    // Every rule whose media holds, and where to look for it: by its
    // element's id, class, or name, or anywhere.
    let mut rules: Vec<&Rule> = Vec::new();
    let mut media_cache: BTreeMap<&str, bool> = BTreeMap::new();
    for sheet in &sheets {
        for rule in &sheet.sheet().rules {
            let holds = rule.media.iter().all(|condition| *media_cache.entry(condition.as_str()).or_insert_with(|| media_matches(condition, env)));
            if holds && rules.len() < MAX_RULES {
                rules.push(rule);
            }
        }
    }
    let (mut by_id, mut by_class, mut by_name, mut anywhere): (BTreeMap<String, Vec<usize>>, BTreeMap<String, Vec<usize>>, BTreeMap<String, Vec<usize>>, Vec<usize>) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), Vec::new());
    for (index, rule) in rules.iter().enumerate() {
        match rule.selector.key() {
            Key::Id(id) => by_id.entry(id).or_default().push(index),
            Key::Class(class) => by_class.entry(class).or_default().push(index),
            Key::Name(name) => by_name.entry(name).or_default().push(index),
            Key::Any => anywhere.push(index),
        }
    }
    let mut styles = Styles { by_node: vec![None; tree.nodes.len()], styled };
    let root = Style::root();
    let mut root_size = 16.0;
    // Each element after its parent (no recursion: pages nest deeply).
    // Each element after its parent, entering it and leaving it after
    // what's inside (no recursion: pages nest deeply), counting the ids,
    // classes and names of the elements open around it.
    let mut stack: Vec<(NodeId, bool)> = tree.children(DOCUMENT).iter().rev().map(|&c| (c, true)).collect();
    let mut candidates: Vec<usize> = Vec::new();
    let mut around: BTreeMap<(u8, &str), u32> = BTreeMap::new();
    while let Some((node, entering)) = stack.pop() {
        let Data::Element { name, attributes } = &tree.nodes[node].data else { continue };
        if !entering {
            for feature in features(attributes).into_iter().chain([(2u8, name.as_str())]) {
                if let Some(count) = around.get_mut(&feature) {
                    *count -= 1;
                    if *count == 0 {
                        around.remove(&feature);
                    }
                }
            }
            continue;
        }
        let parent = tree.parent(node).and_then(|p| styles.get(p)).unwrap_or(&root).clone();
        let mut style = Style::inherit(&parent);
        defaults(&mut style, tree, node, name);
        candidates.clear();
        candidates.extend_from_slice(&anywhere);
        if let Some(list) = by_name.get(name.as_str()) {
            candidates.extend_from_slice(list);
        }
        for (key, value) in attributes {
            match key.as_str() {
                "id" => {
                    if let Some(list) = by_id.get(value.as_str()) {
                        candidates.extend_from_slice(list);
                    }
                }
                "class" => {
                    for class in value.split_whitespace() {
                        if let Some(list) = by_class.get(class) {
                            candidates.extend_from_slice(list);
                        }
                    }
                }
                _ => {}
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        // Which declarations win: important ones, then the style
        // attribute, then the most specific, then the last.
        let mut winners: Vec<((bool, bool, (u32, u32, u32), usize), &Declaration)> = Vec::new();
        for &index in &candidates {
            let rule = rules[index];
            let present = |need: &Need| match need {
                Need::Id(id) => around.contains_key(&(0, id.as_str())),
                Need::Class(class) => around.contains_key(&(1, class.as_str())),
                Need::Name(name) => around.contains_key(&(2, name.as_str())),
            };
            if rule.needs.iter().all(present) && tree.matches(node, &rule.selector) {
                for declaration in rule.declarations.iter() {
                    winners.push(((declaration.important, false, rule.specificity, index), declaration));
                }
            }
        }
        let inline = attributes.iter().find(|(k, _)| k == "style").map(|(_, v)| parse_declarations(v)).unwrap_or_default();
        for declaration in &inline {
            winners.push(((declaration.important, true, (0, 0, 0), usize::MAX), declaration));
        }
        winners.sort_by(|a, b| a.0.cmp(&b.0));
        // Custom properties first, so var() finds them whatever the order.
        let context = Context { parent: &parent, root_size };
        let mut hiding = Hiding::default();
        for (_, declaration) in winners.iter().filter(|(_, d)| d.name.starts_with("--")) {
            apply(&mut style, &mut hiding, declaration, &context);
        }
        for (_, declaration) in winners.iter().filter(|(_, d)| !d.name.starts_with("--")) {
            apply(&mut style, &mut hiding, declaration, &context);
        }
        let screen_reader_only = hiding.positioned && (hiding.tiny || hiding.clipped || hiding.far);
        style.hidden = style.display == Display::None || !style.visible || hiding.transparent || screen_reader_only || hiding.clipped && hiding.tiny;
        if name == "html" {
            root_size = style.size;
        }
        styles.by_node[node] = Some(style);
        for feature in features(attributes).into_iter().chain([(2u8, name.as_str())]) {
            *around.entry(feature).or_insert(0) += 1;
        }
        stack.push((node, false));
        stack.extend(tree.children(node).iter().rev().map(|&c| (c, true)));
    }
    styles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom;

    const ENV: Env = Env { width: 1000.0, height: 700.0, dark: false };

    fn styled(html: &str) -> (Tree, Styles) {
        let tree = dom::parse(html);
        let styles = compute(&tree, &[], &ENV);
        (tree, styles)
    }

    fn of<'a>(tree: &Tree, styles: &'a Styles, id: &str) -> &'a Style {
        styles.get(tree.by_id(DOCUMENT, id).unwrap()).unwrap()
    }

    #[test]
    fn reads_sheets() {
        let sheet = parse(
            "/* a comment { */ @charset 'utf-8'; @import url('more.css') screen; p, .a > b:hover { color: red !important; margin: 0 }
             @media (max-width: 600px) { p { color: blue } } @font-face { font-family: x; src: url(x.woff) }
             .x { &:hover { color: red } color: green; content: '{;}' } li::before { content: '-' } a{}",
        );
        // p and .a > b:hover are two rules, the one in @media a third, .x a
        // fourth, li::before a fifth (it never matches); a{} has nothing.
        assert_eq!(sheet.len(), 5);
        assert_eq!(sheet.imports, [(String::from("more.css"), String::from("screen"))]);
        assert_eq!(sheet.rules[0].declarations[0], Declaration { name: String::from("color"), value: String::from("red"), important: true });
        assert_eq!(sheet.rules[3].declarations.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["color", "content"]);
        assert_eq!(*sheet.rules[2].media, [String::from("(max-width: 600px)")]);
    }

    #[test]
    fn colors_and_lengths() {
        assert_eq!(color("#fff", None), Some((0xFFFFFF, 1.0)));
        assert_eq!(color("#336699", None), Some((0x336699, 1.0)));
        assert_eq!(color("rgb(255, 0, 128)", None), Some((0xFF0080, 1.0)));
        assert_eq!(color("rgb(255 0 128 / 50%)", None).map(|c| c.1), Some(0.5));
        assert_eq!(color("hsl(120, 100%, 25%)", None), Some((0x008000, 1.0)));
        assert_eq!(color("RebeccaPurple", None), Some((0x663399, 1.0)));
        assert_eq!(color("transparent", None).map(|c| c.1), Some(0.0));
        assert_eq!(color("currentColor", Some(0x123456)), Some((0x123456, 1.0)));
        assert_eq!(length("1.5em", 20.0, 16.0), Some(30.0));
        assert_eq!(length("2rem", 20.0, 16.0), Some(32.0));
        assert_eq!(length("12pt", 16.0, 16.0), Some(16.0));
        let mut vars = BTreeMap::new();
        vars.insert(String::from("--a"), String::from("var(--b)"));
        vars.insert(String::from("--b"), String::from("#222"));
        assert_eq!(substitute("1px solid var(--a)", &vars, 0).as_deref(), Some("1px solid #222"));
        assert_eq!(substitute("var(--missing, var(--b))", &vars, 0).as_deref(), Some("#222"));
        assert_eq!(substitute("var(--missing)", &vars, 0), None);
    }

    #[test]
    fn media_queries() {
        assert!(media_matches("screen and (min-width: 800px)", &ENV));
        assert!(!media_matches("(max-width: 600px)", &ENV));
        assert!(media_matches("print, (width >= 900px)", &ENV));
        assert!(!media_matches("print", &ENV));
        assert!(media_matches("not print", &ENV));
        assert!(!media_matches("(prefers-color-scheme: dark)", &ENV));
        assert!(media_matches("(400px <= width < 1200px)", &ENV));
        assert!(media_matches("", &ENV));
    }

    #[test]
    fn the_cascade() {
        let (tree, styles) = styled(
            "<style>
               :root { --text: #202122; --link: #36c }
               body { color: var(--text); background: #fff url(x.png) }
               p { color: green } .note { color: red } #special { color: purple } p.note { font-weight: bold }
               .big { font-size: 2em } .hide { display: none } .menu li { display: inline } .ghost { visibility: hidden }
               .ghost .seen { visibility: visible } .sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip: rect(0 0 0 0) }
               .c { text-align: center; text-transform: uppercase } .imp { color: orange !important }
               @media (max-width: 600px) { p { color: blue } }
             </style>
             <body><p id=a>plain</p><p id=b class=note>note</p><p id=c class=note style='color: teal'>inline</p>
             <p id=special class='note imp' style='color: teal'>important</p><div class=big><span id=d>big</span></div>
             <div id=e class=hide><b id=f>gone</b></div><ul class=menu><li id=g>one</li></ul><div class=ghost><span id=h>x</span><span id=i class=seen>y</span></div>
             <span id=j class=sr>for screen readers</span><h1 id=k>title</h1><div id=l class=c>mid</div><b id=m>bold</b></body>",
        );
        assert!(styles.styled);
        let body = styles.get(tree.first_named("body").unwrap()).unwrap();
        assert_eq!((body.color, body.background), (Some(0x202122), Some(0xFFFFFF)));
        assert_eq!(of(&tree, &styles, "a").color, Some(0x008000), "p beats the inherited colour");
        assert_eq!(of(&tree, &styles, "b").color, Some(0xFF0000), "a class beats a name");
        assert!(of(&tree, &styles, "b").bold);
        assert_eq!(of(&tree, &styles, "c").color, Some(0x008080), "the style attribute beats rules");
        assert_eq!(of(&tree, &styles, "special").color, Some(0xFFA500), "!important beats the style attribute");
        let d = of(&tree, &styles, "d");
        assert_eq!((d.size, d.sized), (32.0, true), "inherited from 2em");
        assert!(of(&tree, &styles, "e").hidden);
        assert_eq!(of(&tree, &styles, "g").display, Display::Inline);
        assert!(of(&tree, &styles, "h").hidden && !of(&tree, &styles, "i").hidden);
        assert!(of(&tree, &styles, "j").hidden, "text only for screen readers");
        let k = of(&tree, &styles, "k");
        assert_eq!((k.bold, k.size, k.sized), (true, 32.0, false), "the browser's own h1");
        let l = of(&tree, &styles, "l");
        assert_eq!((l.align, l.transform), (Align::Center, Transform::Upper));
        assert!(of(&tree, &styles, "m").bold);
        // A page without style sheets isn't drawn in its own colours.
        let (_, plain) = styled("<p style='color: red'>x</p>");
        assert!(!plain.styled);
    }
}
