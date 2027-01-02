//! Styles: `<style>` sheets (simple selectors: type, class, id, universal,
//! attribute presence and value, with descendant and child combinators),
//! the `style` attribute and presentation attributes, cascaded by
//! specificity and `!important`, then inherited the way SVG's properties
//! are.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::color::{self, Color};
use crate::path::Numbers;
use crate::raster::FillRule;
use crate::xml::Document;

// ---------------------------------------------------------------------------
// Values.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Number,
    Percent,
    Em,
    Ex,
}

/// A length, in user units (absolute units already converted) or relative
/// to something.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Length {
    pub value: f32,
    pub unit: Unit,
}

impl Length {
    pub const ZERO: Length = Length { value: 0.0, unit: Unit::Number };

    pub const fn number(value: f32) -> Length {
        Length { value, unit: Unit::Number }
    }

    /// In user units: `reference` is what 100% means.
    pub fn resolve(&self, reference: f32, font_size: f32) -> f32 {
        match self.unit {
            Unit::Number => self.value,
            Unit::Percent => self.value / 100.0 * reference,
            Unit::Em => self.value * font_size,
            Unit::Ex => self.value * font_size / 2.0,
        }
    }
}

/// Parses a length (`10`, `10px`, `2mm`, `50%`...).
pub fn parse_length(text: &str) -> Option<Length> {
    let text = text.trim();
    let mut numbers = Numbers::new(text);
    let value = numbers.number()?;
    let unit = text[numbers.at..].trim();
    let (scale, unit) = match unit.to_ascii_lowercase().as_str() {
        "" | "px" => (1.0, Unit::Number),
        "%" => (1.0, Unit::Percent),
        "pt" => (4.0 / 3.0, Unit::Number),
        "pc" => (16.0, Unit::Number),
        "in" => (96.0, Unit::Number),
        "cm" => (96.0 / 2.54, Unit::Number),
        "mm" => (96.0 / 25.4, Unit::Number),
        "q" => (96.0 / 101.6, Unit::Number),
        "em" | "rem" => (1.0, Unit::Em),
        "ex" => (1.0, Unit::Ex),
        _ => return None,
    };
    Some(Length { value: value * scale, unit })
}

/// A list of lengths (for `stroke-dasharray`).
pub fn parse_lengths(text: &str) -> Option<Vec<Length>> {
    text.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()).map(parse_length).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    None,
    Color(Color),
    /// The `color` property, resolved where it's used.
    CurrentColor,
    /// A paint server (`url(#id)`), and what to use if it's missing.
    Server(String, alloc::boxed::Box<Paint>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

/// Every property's computed value for one element.
#[derive(Clone, Debug)]
pub struct Style {
    // Inherited.
    pub fill: Paint,
    pub fill_opacity: f32,
    pub fill_rule: FillRule,
    pub stroke: Paint,
    pub stroke_opacity: f32,
    pub stroke_width: Length,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub miter_limit: f32,
    pub dashes: Option<Vec<Length>>,
    pub dash_offset: Length,
    pub color: Color,
    pub visible: bool,
    pub clip_rule: FillRule,
    pub font_size: f32,
    pub stroke_first: bool,
    // Not inherited.
    pub display: bool,
    pub opacity: f32,
    pub clip_path: Option<String>,
    pub mask: Option<String>,
    /// `None` for currentColor.
    pub stop_color: Option<Color>,
    pub stop_opacity: f32,
    pub non_scaling_stroke: bool,
    /// CSS custom properties (`--name: value`), inherited.
    pub variables: Vec<(String, String)>,
    /// Whether filters work in linear RGB (`color-interpolation-filters`),
    /// inherited.
    pub linear_filters: bool,
    /// Whether pictures are smoothed when scaled (`image-rendering`),
    /// inherited.
    pub smooth_images: bool,
    /// Not inherited: a filter, and the colour floods fill with (`None`
    /// for currentColor).
    pub filter: Option<String>,
    pub flood_color: Option<Color>,
    pub flood_opacity: f32,
}

impl Style {
    /// The initial values, with `color` (currentColor) as given.
    pub fn initial(color: Color) -> Style {
        Style {
            fill: Paint::Color(Color::BLACK),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: Paint::None,
            stroke_opacity: 1.0,
            stroke_width: Length::number(1.0),
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
            dashes: None,
            dash_offset: Length::ZERO,
            color,
            visible: true,
            clip_rule: FillRule::NonZero,
            font_size: 16.0,
            stroke_first: false,
            display: true,
            opacity: 1.0,
            clip_path: None,
            mask: None,
            stop_color: Some(Color::BLACK),
            stop_opacity: 1.0,
            non_scaling_stroke: false,
            variables: Vec::new(),
            linear_filters: true,
            smooth_images: true,
            filter: None,
            flood_color: Some(Color::BLACK),
            flood_opacity: 1.0,
        }
    }

    /// A child's starting point: inherited properties kept, the others
    /// reset.
    pub fn inherit(&self) -> Style {
        Style {
            display: true,
            opacity: 1.0,
            clip_path: None,
            mask: None,
            stop_color: Some(Color::BLACK),
            stop_opacity: 1.0,
            non_scaling_stroke: false,
            filter: None,
            flood_color: Some(Color::BLACK),
            flood_opacity: 1.0,
            ..self.clone()
        }
    }
}

/// The properties styles may set, as presentation attributes too.
pub const PROPERTIES: [&str; 28] = [
    "filter",
    "flood-color",
    "flood-opacity",
    "color-interpolation-filters",
    "image-rendering",
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-opacity",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "color",
    "visibility",
    "clip-rule",
    "font-size",
    "paint-order",
    "display",
    "opacity",
    "clip-path",
    "mask",
    "stop-color",
    "stop-opacity",
    "vector-effect",
];

fn parse_opacity(value: &str) -> Option<f32> {
    let value = value.trim();
    let number = match value.strip_suffix('%') {
        Some(p) => p.trim().parse::<f32>().ok()? / 100.0,
        None => value.parse::<f32>().ok()?,
    };
    Some(number.clamp(0.0, 1.0))
}

fn parse_url(value: &str) -> Option<(String, &str)> {
    let rest = value.trim().strip_prefix("url(")?;
    let close = rest.find(')')?;
    let inner = rest[..close].trim().trim_matches(|c| c == '"' || c == '\'');
    let id = inner.strip_prefix('#')?;
    Some((id.to_string(), rest[close + 1..].trim()))
}

fn parse_paint(value: &str) -> Option<Paint> {
    let value = value.trim();
    if let Some((id, fallback)) = parse_url(value) {
        let fallback = match fallback {
            "" => Paint::None,
            other => parse_paint(other)?,
        };
        return Some(Paint::Server(id, alloc::boxed::Box::new(fallback)));
    }
    match value {
        "none" => Some(Paint::None),
        "currentColor" | "currentcolor" => Some(Paint::CurrentColor),
        _ => color::parse(value).map(Paint::Color),
    }
}

impl Style {
    /// Applies one declaration (ignored if its value isn't valid, as CSS
    /// asks). `parent` is for `inherit`.
    pub fn apply(&mut self, property: &str, value: &str, parent: &Style) {
        let value = value.trim();
        if property.starts_with("--") {
            match self.variables.iter_mut().find(|(n, _)| n == property) {
                Some(entry) => entry.1 = value.to_string(),
                None => self.variables.push((property.to_string(), value.to_string())),
            }
            return;
        }
        let substituted;
        let value = if value.contains("var(") {
            // An undefined variable without a fallback makes the
            // declaration count for nothing.
            let Some(v) = self.substitute(value, 0) else { return };
            substituted = v;
            substituted.trim()
        } else {
            value
        };
        if value == "inherit" {
            match property {
                "fill" => self.fill = parent.fill.clone(),
                "stroke" => self.stroke = parent.stroke.clone(),
                "opacity" => self.opacity = parent.opacity,
                "color" => self.color = parent.color,
                "stop-color" => self.stop_color = parent.stop_color,
                "stop-opacity" => self.stop_opacity = parent.stop_opacity,
                "display" => self.display = parent.display,
                "clip-path" => self.clip_path = parent.clip_path.clone(),
                "visibility" => self.visible = parent.visible,
                _ => {}
            }
            return;
        }
        let rule = |v: &str| match v {
            "nonzero" => Some(FillRule::NonZero),
            "evenodd" => Some(FillRule::EvenOdd),
            _ => None,
        };
        match property {
            "fill" => {
                if let Some(p) = parse_paint(value) {
                    self.fill = p;
                }
            }
            "stroke" => {
                if let Some(p) = parse_paint(value) {
                    self.stroke = p;
                }
            }
            "fill-opacity" => self.fill_opacity = parse_opacity(value).unwrap_or(self.fill_opacity),
            "stroke-opacity" => self.stroke_opacity = parse_opacity(value).unwrap_or(self.stroke_opacity),
            "opacity" => self.opacity = parse_opacity(value).unwrap_or(self.opacity),
            "stop-opacity" => self.stop_opacity = parse_opacity(value).unwrap_or(self.stop_opacity),
            "fill-rule" => self.fill_rule = rule(value).unwrap_or(self.fill_rule),
            "clip-rule" => self.clip_rule = rule(value).unwrap_or(self.clip_rule),
            "stroke-width" => {
                if let Some(l) = parse_length(value).filter(|l| l.value >= 0.0) {
                    self.stroke_width = l;
                }
            }
            "stroke-linecap" => {
                self.line_cap = match value {
                    "butt" => LineCap::Butt,
                    "round" => LineCap::Round,
                    "square" => LineCap::Square,
                    _ => self.line_cap,
                }
            }
            "stroke-linejoin" => {
                self.line_join = match value {
                    "miter" | "miter-clip" | "arcs" => LineJoin::Miter,
                    "round" => LineJoin::Round,
                    "bevel" => LineJoin::Bevel,
                    _ => self.line_join,
                }
            }
            "stroke-miterlimit" => {
                if let Some(m) = value.parse::<f32>().ok().filter(|m| *m >= 1.0) {
                    self.miter_limit = m;
                }
            }
            "stroke-dasharray" => {
                if value == "none" {
                    self.dashes = None;
                } else if let Some(list) = parse_lengths(value) {
                    self.dashes = Some(list);
                }
            }
            "stroke-dashoffset" => self.dash_offset = parse_length(value).unwrap_or(self.dash_offset),
            "color" => {
                if let Some(c) = color::parse(value) {
                    self.color = c;
                }
            }
            "visibility" => {
                self.visible = match value {
                    "visible" => true,
                    "hidden" | "collapse" => false,
                    _ => self.visible,
                }
            }
            "font-size" => {
                if let Some(l) = parse_length(value) {
                    self.font_size = l.resolve(parent.font_size, parent.font_size);
                }
            }
            "paint-order" => self.stroke_first = value.split_whitespace().next() == Some("stroke"),
            "display" => self.display = value != "none",
            "clip-path" => self.clip_path = parse_url(value).map(|(id, _)| id),
            "mask" => self.mask = parse_url(value).map(|(id, _)| id),
            "stop-color" => {
                if value == "currentColor" || value == "currentcolor" {
                    self.stop_color = None;
                } else if let Some(c) = color::parse(value) {
                    self.stop_color = Some(c);
                }
            }
            "vector-effect" => self.non_scaling_stroke = value == "non-scaling-stroke",
            "filter" => self.filter = parse_url(value).map(|(id, _)| id),
            "flood-color" => {
                if value == "currentColor" || value == "currentcolor" {
                    self.flood_color = None;
                } else if let Some(c) = color::parse(value) {
                    self.flood_color = Some(c);
                }
            }
            "flood-opacity" => self.flood_opacity = parse_opacity(value).unwrap_or(self.flood_opacity),
            "color-interpolation-filters" => {
                self.linear_filters = match value {
                    "sRGB" | "srgb" => false,
                    "linearRGB" | "linearrgb" | "auto" => true,
                    _ => self.linear_filters,
                }
            }
            "image-rendering" => self.smooth_images = !matches!(value, "pixelated" | "crisp-edges" | "optimizeSpeed" | "optimizespeed"),
            _ => {}
        }
    }
}

impl Style {
    /// Replaces `var(--name, fallback)` with the variable's value, or the
    /// fallback.
    fn substitute(&self, value: &str, depth: usize) -> Option<String> {
        if depth > 8 {
            return None;
        }
        let mut out = String::new();
        let mut rest = value;
        while let Some(i) = rest.find("var(") {
            out.push_str(&rest[..i]);
            let inner_start = i + 4;
            // Its closing parenthesis.
            let mut level = 1;
            let mut end = None;
            for (j, c) in rest[inner_start..].char_indices() {
                match c {
                    '(' => level += 1,
                    ')' => {
                        level -= 1;
                        if level == 0 {
                            end = Some(inner_start + j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end?;
            let inner = &rest[inner_start..end];
            let (name, fallback) = match inner.find(',') {
                Some(comma) => (inner[..comma].trim(), Some(inner[comma + 1..].trim())),
                None => (inner.trim(), None),
            };
            let replacement = match self.variables.iter().find(|(n, _)| n == name) {
                Some((_, v)) => v.clone(),
                None => fallback?.to_string(),
            };
            let replacement = if replacement.contains("var(") { self.substitute(&replacement, depth + 1)? } else { replacement };
            out.push_str(&replacement);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Style sheets.

#[derive(Clone, Debug, Default)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    /// An attribute that must be there, and perhaps its value.
    attributes: Vec<(String, Option<String>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Clone, Debug)]
struct Selector {
    /// Right to left: the element's own compound first, then each step
    /// out with how it's related.
    parts: Vec<(Compound, Combinator)>,
    specificity: u32,
}

#[derive(Clone, Debug)]
struct Rule {
    selectors: Vec<Selector>,
    declarations: Vec<(String, String, bool)>,
}

#[derive(Clone, Debug, Default)]
pub struct Sheet {
    rules: Vec<Rule>,
}

fn parse_compound(text: &str) -> Option<Compound> {
    let mut compound = Compound::default();
    let mut rest = text;
    let name_end = |s: &str| s.find(|c: char| matches!(c, '.' | '#' | '[' | ':')).unwrap_or(s.len());
    if !rest.starts_with(['.', '#', '[', ':']) {
        let end = name_end(rest);
        let tag = &rest[..end];
        if tag != "*" {
            compound.tag = Some(tag.to_string());
        }
        rest = &rest[end..];
    }
    while let Some(c) = rest.chars().next() {
        match c {
            '.' | '#' => {
                let end = name_end(&rest[1..]) + 1;
                let name = rest[1..end].to_string();
                if name.is_empty() {
                    return None;
                }
                if c == '.' {
                    compound.classes.push(name);
                } else {
                    compound.id = Some(name);
                }
                rest = &rest[end..];
            }
            '[' => {
                let close = rest.find(']')?;
                let inside = &rest[1..close];
                match inside.split_once('=') {
                    Some((name, value)) if !name.ends_with(['~', '|', '^', '$', '*']) => {
                        compound.attributes.push((name.trim().to_string(), Some(value.trim().trim_matches(|c| c == '"' || c == '\'').to_string())))
                    }
                    Some(_) => return None,
                    None => compound.attributes.push((inside.trim().to_string(), None)),
                }
                rest = &rest[close + 1..];
            }
            // Pseudo-classes (hover, and the like) never match a picture.
            _ => return None,
        }
    }
    Some(compound)
}

fn parse_selector(text: &str) -> Option<Selector> {
    let spaced = text.replace('>', " > ");
    let mut parts = Vec::new();
    let mut combinator = Combinator::Descendant;
    let mut specificity = 0;
    for token in spaced.split_whitespace().rev() {
        if token == ">" {
            combinator = Combinator::Child;
            continue;
        }
        if matches!(token, "+" | "~") {
            return None;
        }
        let compound = parse_compound(token)?;
        specificity += compound.id.is_some() as u32 * 10000 + (compound.classes.len() + compound.attributes.len()) as u32 * 100 + compound.tag.is_some() as u32;
        // The combinator read belongs between this compound and the one
        // after it (to its right), already pushed.
        if let Some(last) = parts.last_mut() {
            let (_, c): &mut (Compound, Combinator) = last;
            *c = combinator;
        }
        parts.push((compound, Combinator::Descendant));
        combinator = Combinator::Descendant;
    }
    (!parts.is_empty()).then_some(Selector { parts, specificity })
}

/// Splits declarations (`a: b; c: d !important`).
pub fn parse_declarations(text: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut push = |piece: &str| {
        if let Some((name, value)) = piece.split_once(':') {
            let value = value.trim();
            let (value, important) = match value.strip_suffix("!important") {
                Some(v) => (v.trim_end(), true),
                None => (value, false),
            };
            // Custom properties' names keep their case.
            let name = name.trim();
            let name = if name.starts_with("--") { name.to_string() } else { name.to_ascii_lowercase() };
            out.push((name, value.to_string(), important));
        }
    };
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b';' if depth <= 0 => {
                push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    push(&text[start..]);
    out
}

/// Takes CSS comments out.
fn strip_comments(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = match rest[i + 2..].find("*/") {
            Some(end) => &rest[i + 2 + end + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

impl Sheet {
    /// Adds a style sheet's rules (at-rules, `@media` included, are
    /// skipped).
    pub fn add(&mut self, css: &str) {
        let css = strip_comments(css);
        let mut rest = css.as_str();
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            if rest.starts_with('@') {
                // Up to its ';', or past its block.
                let semicolon = rest.find(';');
                let open = rest.find('{');
                match (semicolon, open) {
                    (Some(s), Some(o)) if s < o => rest = &rest[s + 1..],
                    (_, Some(o)) => {
                        let mut depth = 0;
                        let mut end = rest.len();
                        for (i, c) in rest[o..].char_indices() {
                            match c {
                                '{' => depth += 1,
                                '}' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        end = o + i + 1;
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                        rest = &rest[end..];
                    }
                    (Some(s), None) => rest = &rest[s + 1..],
                    (None, None) => break,
                }
                continue;
            }
            let Some(open) = rest.find('{') else { break };
            let close = rest[open..].find('}').map_or(rest.len(), |c| open + c);
            let selectors: Vec<Selector> = rest[..open].split(',').filter_map(|s| parse_selector(s.trim())).collect();
            let declarations = parse_declarations(&rest[open + 1..close]);
            if !selectors.is_empty() {
                self.rules.push(Rule { selectors, declarations });
            }
            rest = &rest[(close + 1).min(rest.len())..];
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The declarations that apply to element `index`, lowest priority
    /// first (not counting presentation attributes and `style`).
    pub fn matching(&self, document: &Document, index: usize) -> Vec<(u32, usize, &(String, String, bool))> {
        let mut found = Vec::new();
        for (order, rule) in self.rules.iter().enumerate() {
            let best = rule.selectors.iter().filter(|s| matches(document, index, s)).map(|s| s.specificity).max();
            if let Some(specificity) = best {
                for declaration in &rule.declarations {
                    found.push((specificity, order, declaration));
                }
            }
        }
        found.sort_by_key(|&(specificity, order, _)| (specificity, order));
        found
    }
}

fn compound_matches(document: &Document, index: usize, compound: &Compound) -> bool {
    let element = &document.elements[index];
    if compound.tag.as_ref().is_some_and(|t| *t != element.name) {
        return false;
    }
    if compound.id.as_ref().is_some_and(|id| element.attribute("id") != Some(id.as_str())) {
        return false;
    }
    if !compound.classes.is_empty() {
        let classes = element.attribute("class").unwrap_or("");
        if !compound.classes.iter().all(|c| classes.split_whitespace().any(|have| have == c)) {
            return false;
        }
    }
    compound.attributes.iter().all(|(name, value)| match (element.attribute(name), value) {
        (Some(have), Some(want)) => have == want,
        (Some(_), None) => true,
        (None, _) => false,
    })
}

fn matches(document: &Document, index: usize, selector: &Selector) -> bool {
    fn from(document: &Document, index: usize, parts: &[(Compound, Combinator)]) -> bool {
        let Some(((compound, combinator), rest)) = parts.split_first() else { return true };
        if !compound_matches(document, index, compound) {
            return false;
        }
        if rest.is_empty() {
            return true;
        }
        let mut parent = document.elements[index].parent;
        match combinator {
            Combinator::Child => parent.is_some_and(|p| from(document, p, rest)),
            Combinator::Descendant => {
                while let Some(p) = parent {
                    if from(document, p, rest) {
                        return true;
                    }
                    parent = document.elements[p].parent;
                }
                false
            }
        }
    }
    from(document, index, &selector.parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::parse;

    #[test]
    fn cascades() {
        let document = parse("<svg><g class=\"a\"><path id=\"p\" class=\"b c\" data-x=\"1\"/></g><rect class=\"b\"/></svg>");
        let mut sheet = Sheet::default();
        sheet.add(
            "/* c */ @import url(x.css); @media (max-width: 1px) { path { fill: red } }\n\
             path { fill: blue; stroke: green !important } .b { fill: yellow }\n\
             g > .c { stroke-width: 3 } svg .b.c { opacity: .5 } #p { color: red } [data-x=\"1\"] { fill-rule: evenodd }\n\
             a:hover path { fill: pink } rect + path { fill: pink }",
        );
        let found = sheet.matching(&document, 2);
        let names: Vec<(&str, &str)> = found.iter().map(|(_, _, d)| (d.0.as_str(), d.1.as_str())).collect();
        assert_eq!(names, [("fill", "blue"), ("stroke", "green"), ("fill", "yellow"), ("fill-rule", "evenodd"), ("stroke-width", "3"), ("opacity", ".5"), ("color", "red")]);
        let found = sheet.matching(&document, 3);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn parses_values() {
        assert_eq!(parse_length("2in"), Some(Length::number(192.0)));
        assert_eq!(parse_length("50%"), Some(Length { value: 50.0, unit: Unit::Percent }));
        assert_eq!(parse_length("1e1px"), Some(Length::number(10.0)));
        assert_eq!(parse_length("3furlongs"), None);
        let declarations = parse_declarations("fill: url(data:a;b) ; stroke:red!important;;bogus");
        assert_eq!(declarations, [("fill".into(), "url(data:a;b)".into(), false), ("stroke".into(), "red".into(), true)]);
        let mut style = Style::initial(Color::BLACK);
        let parent = style.clone();
        style.apply("color", "#00f", &parent);
        style.apply("fill", "currentColor", &parent);
        assert_eq!(style.fill, Paint::CurrentColor);
        assert_eq!(style.color, Color::rgb(0x0000FF));
        style.apply("stroke", "url(#g) red", &parent);
        assert_eq!(style.stroke, Paint::Server("g".into(), alloc::boxed::Box::new(Paint::Color(Color::rgb(0xFF0000)))));
        style.apply("fill", "nonsense", &parent);
        assert_eq!(style.fill, Paint::CurrentColor);
        style.apply("fill", "var(--missing, var(--also-missing, #0f0))", &parent);
        assert_eq!(style.fill, Paint::Color(Color::rgb(0x00FF00)));
        style.apply("--accent", "#123456", &parent);
        style.apply("stroke", "var(--accent)", &parent);
        assert_eq!(style.stroke, Paint::Color(Color::rgb(0x123456)));
        style.apply("stroke", "var(--nothing)", &parent);
        assert_eq!(style.stroke, Paint::Color(Color::rgb(0x123456)));
    }
}
