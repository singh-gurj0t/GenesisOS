//! Reading a page into a [`Document`]: blocks of styled text, the way a
//! reader view shows a page. The HTML is read into a tree first (see
//! [`crate::dom`]), which scripts may change; [`document_of`] reads the
//! tree, with a stack of open elements to know what's bold, what's a link,
//! how deep a list is, and what's hidden. Scripts, style sheets, and
//! anything marked hidden are skipped; there's no CSS. Forms are kept: their
//! boxes to type in and their buttons (each a block of its own), and what
//! the rest of their fields send. Text, pictures and fields remember the
//! element they came from, so a click can go to the page's scripts.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::css::{Align, Display, Style, Styles, Transform};
use crate::dom::{self, DOCUMENT, Data, NodeId, Tree};

/// What kind of block a piece of the page is.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Paragraph,
    /// h1 to h6.
    Heading(u8),
    /// A list item, with its bullet or number.
    Item(String),
    /// Preformatted text (`pre`), shown as it is.
    Preformatted,
    /// A horizontal line.
    Rule,
    /// A picture: which of the document's.
    Image(usize),
    /// A form's box to type in, or its button: which of the document's
    /// fields.
    Field(usize),
}

/// A form on the page: where its answers go, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Form {
    /// Its action, as written ("" for the page itself).
    pub action: String,
    /// Sent as a POST, rather than added to the address (a GET).
    pub post: bool,
    /// Its element in the page's tree.
    pub node: Option<NodeId>,
}

/// What sort of control a form field is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// A box to type in; `secret` for a password.
    Text { secret: bool },
    /// Sent as it is, never shown.
    Hidden,
    /// A button that sends the form.
    Submit,
    /// A tick box, or one of a set of choices: sent if ticked.
    Check,
    /// A list to choose from: sent as what's chosen (not shown).
    Choice,
    /// A button that does what the page's scripts say, rather than send a
    /// form.
    Button,
}

/// The form a button that isn't in one is said to be in.
pub const NO_FORM: usize = usize::MAX;

/// One of a form's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Which of the document's forms it's in.
    pub form: usize,
    pub name: String,
    pub control: Control,
    /// What it holds to start with, or sends (a button, if it has a name).
    pub value: String,
    /// The words shown in an empty box, or on a button.
    pub hint: String,
    pub checked: bool,
    /// Its element in the page's tree.
    pub node: Option<NodeId>,
}

/// A picture on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Its address, as written.
    pub source: String,
    /// What it shows, in words.
    pub alt: String,
    /// The size the page gives it, if it does.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The link it's in, if any.
    pub link: Option<usize>,
    /// Its element in the page's tree.
    pub node: Option<NodeId>,
}

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Which of the document's links it's part of.
    pub link: Option<usize>,
    /// It stands for a picture (its description).
    pub image: bool,
    /// The element it's in, in the page's tree.
    pub node: Option<NodeId>,
    /// Its colour (0xRRGGBB), if the page's style sheets give one.
    pub color: Option<u32>,
    pub underline: bool,
    pub strike: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Block {
    pub kind: Kind,
    pub runs: Vec<Run>,
    /// How deep in lists and in quotations it is.
    pub depth: u8,
    pub quote: u8,
    /// As the page's style sheets have it: lines centred or to the right,
    /// the background behind it, and its text's size (in CSS pixels, if
    /// the page set it).
    pub align: Align,
    pub background: Option<u32>,
    pub size: Option<f32>,
}

impl Block {
    /// Its text, without styles.
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
    /// Each link's address, as written, and its element.
    pub links: Vec<String>,
    pub link_nodes: Vec<Option<NodeId>>,
    pub images: Vec<Picture>,
    /// Where `<base href>` says links are relative to.
    pub base: Option<String>,
    /// Where a `<meta http-equiv="refresh">` sends the reader at once.
    pub refresh: Option<String>,
    /// What the page says it's about (`<meta name="description">`).
    pub description: Option<String>,
    pub forms: Vec<Form>,
    pub fields: Vec<Field>,
    /// The page has style sheets, so it's drawn in its own colours: its
    /// background and text colour (white and black, if it doesn't say).
    pub styled: bool,
    pub background: Option<u32>,
    pub color: Option<u32>,
}

/// Elements that never have an end tag.
pub const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"];

/// Elements that start a new block.
const BLOCKS: &[&str] = &[
    "address", "article", "aside", "blockquote", "body", "center", "dd", "details", "dialog", "div", "dl", "dt", "fieldset", "figcaption", "figure",
    "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "html", "li", "main", "nav", "ol", "p", "pre", "section", "summary", "table",
    "tbody", "thead", "tfoot", "tr", "ul", "caption", "legend", "menu", "hgroup", "search",
];

/// Elements whose contents aren't shown.
const HIDDEN: &[&str] = &["head", "script", "style", "template", "svg", "math", "select", "iframe", "object", "canvas", "video", "audio", "noembed", "map", "datalist", "textarea"];

/// Words in a class or id that mark a site's chrome, which its style sheet
/// would hide or tuck away: drop-down menus, sidebars, navigation boxes,
/// edit links, cookie notices, and the toolbars and panels of Wikipedia's
/// look (its article and talk tabs, its "Appearance" panel).
const CHROME: &[&str] = &[
    "dropdown", "navbox", "sidebar", "noprint", "editsection", "cookie", "popup", "modal", "skip-link", "page-toolbar", "vector-column-end",
    "pinnable-header",
];

/// What an open element changed, to undo when it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Nothing,
    Bold,
    Italic,
    Code,
    Pre,
    Link(Option<usize>),
    List,
    Quote,
    Hidden,
    Block,
    /// The page's main content (`<main>`, or role="main").
    Main,
    /// A form, and the one open before it.
    Form(Option<usize>),
}

struct Builder<'a> {
    document: Document,
    /// Reading the page as a reader view does: just its main content,
    /// without what looks like a site's menus and panels, and small
    /// pictures as their words. (Otherwise everything is kept, for the box
    /// layout.)
    reader: bool,
    /// The elements' styles, if the page's style sheets were read.
    styles: Option<&'a Styles>,
    /// The elements drawn as blocks that are open, innermost last.
    block_nodes: Vec<NodeId>,
    runs: Vec<Run>,
    kind: Kind,
    stack: Vec<(String, Effect)>,
    bold: u32,
    italic: u32,
    code: u32,
    pre: u32,
    hidden: u32,
    quote: u8,
    link: Option<usize>,
    /// Open lists: numbered or not, and the next number.
    lists: Vec<(bool, u32)>,
    /// How many main-content elements are open, and whether each block was
    /// in one.
    main: u32,
    in_main: Vec<bool>,
    /// The form open, if any.
    form: Option<usize>,
    /// The list being chosen from (its field), and whether one of its
    /// choices said it was the one chosen.
    choice: Option<(usize, bool)>,
    /// A box to type lines in, whose text comes next.
    text_area: Option<usize>,
    /// A button whose words come next.
    button: Option<usize>,
    /// Blocks that are search boxes, kept even outside the main content.
    search: Vec<bool>,
    /// The elements being read, outermost first.
    nodes: Vec<NodeId>,
}

impl<'a> Builder<'a> {
    /// The element being read.
    fn node(&self) -> Option<NodeId> {
        self.nodes.last().copied()
    }

    /// Its style.
    fn style(&self) -> Option<&'a Style> {
        let styles = self.styles?;
        styles.get(self.node()?)
    }

    fn depth(&self) -> u8 {
        self.lists.len().min(8) as u8
    }

    /// Ends the block being built, if it has anything in it.
    fn flush(&mut self) {
        let runs = core::mem::take(&mut self.runs);
        let kind = core::mem::replace(&mut self.kind, Kind::Paragraph);
        if kind == Kind::Rule || runs.iter().any(|r| !r.text.trim().is_empty()) {
            let mut runs = runs;
            if kind != Kind::Preformatted {
                // No space at the start or end of a line.
                if let Some(first) = runs.first_mut() {
                    first.text = first.text.trim_start().to_string();
                }
                if let Some(last) = runs.last_mut() {
                    last.text = last.text.trim_end().to_string();
                }
            }
            let block = Block { kind, runs, depth: self.depth(), quote: self.quote, ..Block::default() };
            self.push_block(block);
        }
    }

    fn push_block(&mut self, mut block: Block) {
        // What the style sheets say of the block it's in.
        if let Some(styles) = self.styles {
            let style = self.block_nodes.last().and_then(|&n| styles.get(n)).or_else(|| self.style());
            if let Some(style) = style {
                block.align = style.align;
                block.size = style.sized.then_some(style.size);
            }
            block.background = self.block_nodes.iter().rev().filter_map(|&n| styles.get(n)).find_map(|s| s.background);
        }
        let search = match block.kind {
            Kind::Field(field) => self.searches(self.document.fields[field].form),
            _ => false,
        };
        self.document.blocks.push(block);
        self.in_main.push(self.main > 0);
        self.search.push(search);
    }

    /// Whether a form is for searching (a search box, or one named the way
    /// search boxes are).
    fn searches(&self, form: usize) -> bool {
        self.document.fields.iter().any(|f| f.form == form && matches!(f.name.as_str(), "q" | "query" | "search" | "search_query" | "s" | "p" | "k"))
    }

    /// Adds a field to the open form; shown ones get a block of their own,
    /// and text around it carries on after.
    fn add_field(&mut self, name: &str, control: Control, value: String, hint: String, checked: bool) -> Option<usize> {
        let form = self.form?;
        let node = self.node();
        self.document.fields.push(Field { form, name: name.to_string(), control, value, hint, checked, node });
        let index = self.document.fields.len() - 1;
        if matches!(control, Control::Text { .. } | Control::Submit) && self.hidden == 0 {
            self.field_block(index);
        }
        Some(index)
    }

    /// A field's block of its own; text around it carries on after.
    fn field_block(&mut self, index: usize) {
        let kind = if self.runs.iter().any(|r| !r.text.trim().is_empty()) { Kind::Paragraph } else { self.kind.clone() };
        self.flush();
        let block = Block { kind: Kind::Field(index), runs: Vec::new(), depth: self.depth(), quote: self.quote, ..Block::default() };
        self.push_block(block);
        self.kind = kind;
    }

    /// A button for the page's scripts (in a form or not), labelled
    /// `label` (or, for `<button>`, the words in it).
    fn add_button(&mut self, label: String) -> Option<usize> {
        let node = self.node();
        let form = self.form.unwrap_or(NO_FORM);
        self.document.fields.push(Field { form, name: String::new(), control: Control::Button, value: String::new(), hint: label, checked: false, node });
        let index = self.document.fields.len() - 1;
        self.field_block(index);
        Some(index)
    }

    /// A button outside any form, if it's shown.
    fn loose_button(&mut self, name: &str, attributes: &[(String, String)]) {
        let attribute = |key: &str| attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        let label = attribute("aria-label").or_else(|| attribute("title")).unwrap_or("").to_string();
        match name {
            "button" => self.button = self.add_button(label),
            "input" if attribute("type").is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "button" | "submit" | "reset")) => {
                let label = attribute("value").filter(|v| !v.is_empty()).map_or(label, ToString::to_string);
                self.add_button(if label.is_empty() { String::from("Button") } else { label });
            }
            _ => {}
        }
    }

    /// A form's fields, which count even where they're not shown.
    fn form_field(&mut self, name: &str, attributes: &[(String, String)], hidden_here: bool) {
        let attribute = |key: &str| attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        let field_name = attribute("name").unwrap_or("");
        let value = attribute("value").unwrap_or("").to_string();
        let hint = attribute("placeholder").or_else(|| attribute("aria-label")).or_else(|| attribute("title")).unwrap_or("").to_string();
        let hidden = hidden_here || self.hidden > 0;
        match name {
            "input" => {
                let kind = attribute("type").unwrap_or("text").to_ascii_lowercase();
                let control = match kind.as_str() {
                    "hidden" => Control::Hidden,
                    "submit" | "image" => Control::Submit,
                    "checkbox" | "radio" => Control::Check,
                    "button" | "reset" if !hidden => {
                        let label = if value.is_empty() { String::from("Button") } else { value };
                        self.add_button(label);
                        return;
                    }
                    "button" | "reset" | "file" => return,
                    "password" => Control::Text { secret: true },
                    _ => Control::Text { secret: false },
                };
                let control = if hidden && control != Control::Check { Control::Hidden } else { control };
                let (value, hint) = match (control, kind.as_str()) {
                    (Control::Submit, "image") => (value, attribute("alt").map_or_else(|| String::from("Submit"), ToString::to_string)),
                    (Control::Submit, _) if value.is_empty() => (String::from("Submit"), String::from("Submit")),
                    (Control::Submit, _) => (value.clone(), value),
                    (Control::Check, _) if value.is_empty() => (String::from("on"), hint),
                    _ => (value, hint),
                };
                self.add_field(field_name, control, value, hint, attribute("checked").is_some());
            }
            "button" => {
                let kind = attribute("type").unwrap_or("submit").to_ascii_lowercase();
                let label = attribute("aria-label").or_else(|| attribute("title")).unwrap_or("").to_string();
                if kind == "submit" && !hidden {
                    self.button = self.add_field(field_name, Control::Submit, value, label, false);
                } else if !hidden {
                    self.button = self.add_button(label);
                }
            }
            "textarea" => {
                let control = if hidden { Control::Hidden } else { Control::Text { secret: false } };
                self.text_area = self.add_field(field_name, control, String::new(), hint, false);
            }
            "select" => {
                if let Some(field) = self.add_field(field_name, Control::Choice, String::new(), String::new(), false) {
                    self.choice = Some((field, false));
                }
            }
            "option" => {
                if let Some((field, chosen)) = self.choice
                    && let Some(value) = attribute("value")
                {
                    let selected = attribute("selected").is_some();
                    if selected || (!chosen && self.document.fields[field].value.is_empty()) {
                        self.document.fields[field].value = value.to_string();
                        self.choice = Some((field, chosen || selected));
                    }
                }
            }
            _ => {}
        }
    }

    /// Text (its character references already read).
    fn text(&mut self, text: &str) {
        if self.hidden > 0 || text.is_empty() {
            return;
        }
        let style = self.style();
        let text = if self.pre > 0 || style.is_some_and(|s| s.pre) {
            text.replace("\r\n", "\n")
        } else {
            // Runs of spaces and line breaks show as one space.
            let at_start = self.runs.last().is_none_or(|r| r.text.ends_with(' ') || r.text.ends_with('\n'));
            let mut collapsed = String::with_capacity(text.len());
            let mut space = at_start;
            for c in text.chars() {
                if c.is_whitespace() {
                    if !space {
                        collapsed.push(' ');
                    }
                    space = true;
                } else {
                    collapsed.push(c);
                    space = false;
                }
            }
            collapsed
        };
        if text.is_empty() {
            return;
        }
        let text = match style.map(|s| s.transform) {
            Some(Transform::Upper) => text.to_uppercase(),
            Some(Transform::Lower) => text.to_lowercase(),
            Some(Transform::Capitalize) => {
                let mut out = String::with_capacity(text.len());
                let mut start = self.runs.last().is_none_or(|r| r.text.ends_with(' '));
                for c in text.chars() {
                    if start && c.is_alphabetic() {
                        out.extend(c.to_uppercase());
                    } else {
                        out.push(c);
                    }
                    start = c.is_whitespace();
                }
                out
            }
            _ => text,
        };
        self.push_run(text, false);
    }

    fn push_run(&mut self, text: String, image: bool) {
        let node = self.node();
        // From the style sheets, if they were read; or the elements'.
        let (style, color, underline, strike) = match self.style() {
            Some(s) => ((s.bold, s.italic || image, s.mono || self.pre > 0, self.link), s.color, s.underline, s.strike),
            None => ((self.bold > 0, self.italic > 0 || image, self.code > 0 || self.pre > 0, self.link), None, false, false),
        };
        if let Some(last) = self.runs.last_mut()
            && (last.bold, last.italic, last.code, last.link) == style
            && (last.color, last.underline, last.strike) == (color, underline, strike)
            && last.image == image
            && last.node == node
        {
            last.text.push_str(&text);
            return;
        }
        self.runs.push(Run { text, bold: style.0, italic: style.1, code: style.2, link: style.3, image, node, color, underline, strike });
    }

    fn start(&mut self, name: &str, attributes: &[(String, String)]) {
        let attribute = |key: &str| attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        let css = self.style();
        let css_hidden = css.is_some_and(|s| s.hidden) && !matches!(name, "title" | "base" | "meta" | "html" | "body");
        if matches!(name, "input" | "button" | "textarea" | "select" | "option") {
            let style = attribute("style").unwrap_or("").to_ascii_lowercase().replace(' ', "");
            let hidden_here = attribute("hidden").is_some() || style.contains("display:none") || css_hidden;
            if self.form.is_some() {
                self.form_field(name, attributes, hidden_here);
            } else if self.hidden == 0 && !hidden_here {
                self.loose_button(name, attributes);
            }
        }
        if name == "button" && self.button.is_some() {
            // Its words are its label, not text on the page.
            self.stack.push((name.to_string(), Effect::Hidden));
            self.hidden += 1;
            return;
        }
        match name {
            "title" | "base" | "meta" => {}
            _ if self.hidden > 0 && !VOID.contains(&name) => {
                self.stack.push((name.to_string(), Effect::Hidden));
                self.hidden += 1;
                return;
            }
            _ if self.hidden > 0 => return,
            _ => {}
        }
        // Marked hidden in one of the ways pages do.
        let style = attribute("style").unwrap_or("").to_ascii_lowercase().replace(' ', "");
        let marked = format!("{} {}", attribute("class").unwrap_or(""), attribute("id").unwrap_or("")).to_ascii_lowercase();
        let hidden_here = attribute("hidden").is_some()
            || (self.reader && attribute("aria-hidden") == Some("true"))
            || style.contains("display:none")
            || style.contains("visibility:hidden")
            || css_hidden
            || (self.reader && CHROME.iter().any(|word| marked.contains(word)));
        if hidden_here && VOID.contains(&name) {
            return;
        }
        if HIDDEN.contains(&name) || hidden_here {
            self.stack.push((name.to_string(), Effect::Hidden));
            self.hidden += 1;
            return;
        }
        let mut effect = Effect::Nothing;
        // A block, or text that runs on in the line, as the style sheets
        // say (a menu's items, say), or as the element is.
        let block = match css {
            Some(style) => style.display != Display::Inline,
            None => BLOCKS.contains(&name),
        };
        if block {
            self.flush();
            effect = Effect::Block;
            if !matches!(name, "html" | "body")
                && let Some(node) = self.node()
            {
                self.block_nodes.push(node);
            }
        } else if BLOCKS.contains(&name) && !self.runs.last().is_none_or(|r| r.text.ends_with(' ')) {
            self.push_run(String::from(" "), false);
        }
        match name {
            "base" => self.document.base = attribute("href").map(ToString::to_string),
            "meta" => {
                if attribute("http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
                    && let Some(content) = attribute("content")
                    && let Some(at) = content.to_ascii_lowercase().find("url=")
                {
                    let target = content[at + 4..].trim().trim_matches(['\'', '"']);
                    self.document.refresh = Some(target.to_string());
                }
                let about = attribute("name").or_else(|| attribute("property")).unwrap_or("").to_ascii_lowercase();
                if (about == "description" || about == "og:description")
                    && self.document.description.is_none()
                    && let Some(content) = attribute("content").map(collapse)
                    && !content.is_empty()
                {
                    self.document.description = Some(content);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if block => self.kind = Kind::Heading(name.as_bytes()[1] - b'0'),
            // A list item without its bullet, if the style sheets say.
            "li" if !block || css.is_some_and(|s| s.display != Display::ListItem || s.no_marker) => {}
            "li" => {
                let marker = match self.lists.last_mut() {
                    Some((true, number)) => {
                        *number += 1;
                        format!("{}.", *number - 1)
                    }
                    _ => String::from("•"),
                };
                self.kind = Kind::Item(marker);
            }
            "ul" | "ol" | "menu" => {
                let start = attribute("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                self.lists.push((name == "ol", start));
                effect = Effect::List;
            }
            "dd" => {
                self.lists.push((false, 0));
                effect = Effect::List;
            }
            "pre" => {
                self.kind = Kind::Preformatted;
                self.pre += 1;
                effect = Effect::Pre;
            }
            "blockquote" => {
                self.quote += 1;
                effect = Effect::Quote;
            }
            "hr" => {
                self.kind = Kind::Rule;
                self.flush();
            }
            "br" => self.push_run(String::from("\n"), false),
            "img" => {
                let alt = attribute("alt").map(|a| a.trim().to_string()).unwrap_or_default();
                let number = |key: &str| attribute(key).and_then(|v| v.trim().trim_end_matches("px").parse::<u32>().ok());
                let (width, height) = (number("width"), number("height"));
                // Pages that load pictures late keep the real address in a
                // data- attribute, with a tiny stand-in in src.
                let source = ["data-src", "data-lazy-src", "data-original", "src"]
                    .iter()
                    .filter_map(|key| attribute(key))
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .or_else(|| attribute("srcset").and_then(|set| set.split(',').next()).and_then(|first| first.split_whitespace().next()));
                // Icons stay as their words, if any (in a reader view).
                let small = self.reader && match (width, height) {
                    (Some(w), Some(h)) => w <= 40 && h <= 40,
                    (Some(side), None) | (None, Some(side)) => side <= 24,
                    (None, None) => false,
                };
                match source {
                    Some(source) if !small => {
                        // Its own block; text around it carries on after.
                        let kind = if self.runs.iter().any(|r| !r.text.trim().is_empty()) { Kind::Paragraph } else { self.kind.clone() };
                        self.flush();
                        let node = self.node();
                        self.document.images.push(Picture { source: source.to_string(), alt, width, height, link: self.link, node });
                        let block = Block { kind: Kind::Image(self.document.images.len() - 1), runs: Vec::new(), depth: self.depth(), quote: self.quote, ..Block::default() };
                        self.push_block(block);
                        self.kind = kind;
                    }
                    _ if !alt.is_empty() => self.push_run(format!("[{alt}]"), true),
                    _ => {}
                }
            }
            "a" => {
                effect = Effect::Link(self.link);
                if let Some(href) = attribute("href") {
                    self.document.links.push(href.to_string());
                    let node = self.node();
                    self.document.link_nodes.push(node);
                    self.link = Some(self.document.links.len() - 1);
                }
            }
            "b" | "strong" | "th" | "dt" | "summary" => {
                self.bold += 1;
                effect = Effect::Bold;
            }
            "i" | "em" | "cite" | "var" | "dfn" => {
                self.italic += 1;
                effect = Effect::Italic;
            }
            "code" | "kbd" | "samp" | "tt" => {
                self.code += 1;
                effect = Effect::Code;
            }
            "td" => self.push_run(String::from("  "), false),
            "form" => {
                let post = attribute("method").is_some_and(|m| m.eq_ignore_ascii_case("post"));
                let node = self.node();
                self.document.forms.push(Form { action: attribute("action").unwrap_or("").to_string(), post, node });
                effect = Effect::Form(self.form);
                self.form = Some(self.document.forms.len() - 1);
            }
            _ => {}
        }
        if name == "main" || (attribute("role") == Some("main") && effect == Effect::Block) {
            self.flush();
            self.main += 1;
            effect = Effect::Main;
        }
        if !VOID.contains(&name) {
            self.stack.push((name.to_string(), effect));
        }
    }

    fn end(&mut self, name: &str) {
        // Close everything back to the matching start tag, if it's open.
        let Some(position) = self.stack.iter().rposition(|(open, _)| open == name) else { return };
        while self.stack.len() > position {
            let (open, effect) = self.stack.pop().unwrap();
            match effect {
                Effect::Hidden => self.hidden -= 1,
                Effect::Bold => self.bold -= 1,
                Effect::Italic => self.italic -= 1,
                Effect::Code => self.code -= 1,
                Effect::Pre => {
                    self.flush();
                    self.pre -= 1;
                }
                Effect::Link(previous) => self.link = previous,
                Effect::List => {
                    self.flush();
                    self.lists.pop();
                }
                Effect::Quote => {
                    self.flush();
                    self.quote -= 1;
                }
                Effect::Block => self.flush(),
                Effect::Main => {
                    self.flush();
                    self.main -= 1;
                }
                Effect::Form(previous) => {
                    self.flush();
                    self.form = previous;
                }
                Effect::Nothing => {}
            }
            if open == "select" {
                self.choice = None;
            }
            if open == "th" || open == "td" {
                self.push_run(String::from("  "), false);
            }
        }
    }
}

/// Reads a page's HTML.
pub fn parse(html: &str) -> Document {
    document_of(&dom::parse(html))
}

/// Reads a page from its tree (as scripts have left it).
pub fn document_of(tree: &Tree) -> Document {
    document_styled(tree, None)
}

/// Reads a page from its tree, with its elements' styles (from its style
/// sheets) if they've been worked out: as a reader view shows it.
pub fn document_styled(tree: &Tree, styles: Option<&Styles>) -> Document {
    read(tree, styles, true)
}

/// The words in an element that its page's style shows (as `Tree::words`
/// gives them, without what's hidden: `display: none`, or only for screen
/// readers).
fn shown_words(tree: &Tree, styles: Option<&Styles>, id: NodeId) -> String {
    let mut text = String::new();
    let mut stack: Vec<NodeId> = tree.children(id).iter().rev().copied().collect();
    while let Some(n) = stack.pop() {
        match &tree.nodes[n].data {
            Data::Text(t) => text.push_str(t),
            Data::Element { .. } if styles.and_then(|s| s.get(n)).is_some_and(|s| s.hidden) => {}
            Data::Element { .. } => {
                text.push(' ');
                stack.extend(tree.children(n).iter().rev());
            }
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reads all of a page (not just its main content), for laying it out as
/// boxes: its links, pictures and fields, by element.
pub fn document_whole(tree: &Tree, styles: &Styles) -> Document {
    read(tree, Some(styles), false)
}

fn read(tree: &Tree, styles: Option<&Styles>, reader: bool) -> Document {
    let mut builder = Builder {
        reader,
        styles,
        block_nodes: Vec::new(),
        document: Document::default(),
        runs: Vec::new(),
        kind: Kind::Paragraph,
        stack: Vec::new(),
        bold: 0,
        italic: 0,
        code: 0,
        pre: 0,
        hidden: 0,
        quote: 0,
        link: None,
        lists: Vec::new(),
        main: 0,
        in_main: Vec::new(),
        form: None,
        choice: None,
        text_area: None,
        button: None,
        search: Vec::new(),
        nodes: Vec::new(),
    };
    // Each node, entering it and then leaving it (no recursion: pages nest
    // deeply).
    let mut stack: Vec<(NodeId, bool)> = vec![(DOCUMENT, true)];
    while let Some((id, entering)) = stack.pop() {
        match &tree.nodes[id].data {
            Data::Document => stack.extend(tree.children(id).iter().rev().map(|&c| (c, true))),
            Data::Text(text) => builder.text(text),
            Data::Element { name, .. } if !entering => {
                builder.end(name);
                if builder.block_nodes.last() == Some(&id) {
                    builder.block_nodes.pop();
                }
                // An element that's a block of its own elsewhere, run on in
                // the line here: a space after it.
                if builder.hidden == 0 && BLOCKS.contains(&name.as_str()) && builder.style().is_some_and(|s| s.display == Display::Inline) {
                    builder.push_run(String::from(" "), false);
                }
                builder.nodes.pop();
            }
            Data::Element { name, attributes } => {
                builder.nodes.push(id);
                builder.start(name, attributes);
                if name == "title" && builder.document.title.is_empty() {
                    builder.document.title = collapse(&tree.text_content(id));
                }
                if name == "textarea"
                    && let Some(field) = builder.text_area.take()
                {
                    builder.document.fields[field].value = tree.text_content(id);
                }
                // A button shows the words in it, as in Chrome: in the
                // page's own style, those it shows (an icon's button keeps
                // its words for screen readers only), whatever its
                // `aria-label` says (that's for screen readers too); in
                // the reader view, its label if it has one.
                if name == "button"
                    && let Some(field) = builder.button.take()
                {
                    let words = shown_words(tree, builder.styles, id);
                    let styled = builder.styles.is_some();
                    let field = &mut builder.document.fields[field];
                    if styled && (!words.is_empty() || field.control != Control::Submit) {
                        field.hint = words;
                    } else if field.hint.is_empty() {
                        field.hint = match field.control {
                            Control::Submit if words.is_empty() => String::from("Submit"),
                            _ => words,
                        };
                    }
                }
                if VOID.contains(&name.as_str()) {
                    builder.nodes.pop();
                    continue;
                }
                stack.push((id, false));
                // (The text in a script or a title isn't the page's.)
                if !dom::RAW_TEXT.contains(&name.as_str()) {
                    stack.extend(tree.children(id).iter().rev().map(|&c| (c, true)));
                }
            }
        }
    }
    builder.flush();
    // A page with style sheets is drawn in its own colours.
    if let Some(styles) = styles {
        let style = |name: &str| tree.first_named(name).and_then(|n| styles.get(n));
        let (body, html) = (style("body"), style("html"));
        builder.document.styled = styles.styled;
        builder.document.background = body.and_then(|s| s.background).or_else(|| html.and_then(|s| s.background));
        builder.document.color = body.and_then(|s| s.color).or_else(|| html.and_then(|s| s.color));
    }
    // A page that says where its main content is shows just that, like a
    // reader view: not its menus, sidebars and footers.
    // (Search boxes stay, wherever they are.)
    let mut document = builder.document;
    if builder.reader && builder.in_main.iter().any(|&main| main) {
        let mut keep = builder.in_main.iter().zip(&builder.search);
        document.blocks.retain(|_| keep.next().is_some_and(|(&main, &search)| main || search));
    }
    document
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Turns character references (`&amp;`, `&#233;`, `&#xE9;`) into text.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map(|e| e + 1).unwrap_or(rest.len());
        let name = &rest[1..end];
        let decoded = if let Some(number) = name.strip_prefix('#') {
            let value = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => number.parse().ok(),
            };
            value.and_then(char::from_u32)
        } else {
            named_entity(name)
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end..];
                if rest.starts_with(';') {
                    rest = &rest[1..];
                }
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

fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" | "ensp" | "emsp" | "thinsp" => ' ',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "laquo" => '«',
        "raquo" => '»',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "middot" => '·',
        "times" => '×',
        "divide" => '÷',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        "deg" => '°',
        "plusmn" => '±',
        "minus" => '−',
        "frac12" => '½',
        "frac14" => '¼',
        "frac34" => '¾',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "check" => '✓',
        "iexcl" => '¡',
        "iquest" => '¿',
        "szlig" => 'ß',
        "aacute" => 'á',
        "agrave" => 'à',
        "acirc" => 'â',
        "auml" => 'ä',
        "atilde" => 'ã',
        "aring" => 'å',
        "aelig" => 'æ',
        "ccedil" => 'ç',
        "eacute" => 'é',
        "egrave" => 'è',
        "ecirc" => 'ê',
        "euml" => 'ë',
        "iacute" => 'í',
        "igrave" => 'ì',
        "icirc" => 'î',
        "iuml" => 'ï',
        "ntilde" => 'ñ',
        "oacute" => 'ó',
        "ograve" => 'ò',
        "ocirc" => 'ô',
        "ouml" => 'ö',
        "otilde" => 'õ',
        "oslash" => 'ø',
        "uacute" => 'ú',
        "ugrave" => 'ù',
        "ucirc" => 'û',
        "uuml" => 'ü',
        "yacute" => 'ý',
        "Aacute" => 'Á',
        "Eacute" => 'É',
        "Ouml" => 'Ö',
        "Uuml" => 'Ü',
        "Auml" => 'Ä',
        "Ntilde" => 'Ñ',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_page() {
        let page = r#"<!DOCTYPE html>
<html><head><title>A &amp; B</title><style>p { color: red }</style><script>var x = "<p>not text</p>";</script></head>
<body>
  <h1>Hello,   world</h1>
  <p>Some <b>bold</b> and <i>slanted</i> text, with <a href="/next">a link</a>.<br>And a new line.</p>
  <ul><li>One</li><li>Two <ol><li>Inner</li></ol></li></ul>
  <pre>  keep   this
spacing</pre>
  <div hidden>Secret</div><p style="display: none">Gone</p>
  <img src="cat.png" alt="A cat"> <hr>
  <!-- a comment <p>no</p> -->
  <p>caf&eacute; &#169; &#x2192; &nbsp;5 &lt; 6</p>
</body></html>"#;
        let doc = parse(page);
        assert_eq!(doc.title, "A & B");
        let texts: Vec<String> = doc.blocks.iter().map(Block::text).collect();
        assert_eq!(texts[0], "Hello, world");
        assert_eq!(doc.blocks[0].kind, Kind::Heading(1));
        assert_eq!(texts[1], "Some bold and slanted text, with a link.\nAnd a new line.");
        let runs = &doc.blocks[1].runs;
        assert!(runs.iter().any(|r| r.text == "bold" && r.bold));
        assert!(runs.iter().any(|r| r.text == "slanted" && r.italic));
        assert!(runs.iter().any(|r| r.text == "a link" && r.link == Some(0)));
        assert_eq!(doc.links, ["/next"]);
        assert_eq!((texts[2].as_str(), &doc.blocks[2].kind, doc.blocks[2].depth), ("One", &Kind::Item(String::from("•")), 1));
        assert_eq!((texts[3].as_str(), doc.blocks[3].depth), ("Two", 1));
        assert_eq!((texts[4].as_str(), &doc.blocks[4].kind, doc.blocks[4].depth), ("Inner", &Kind::Item(String::from("1.")), 2));
        assert_eq!((texts[5].as_str(), &doc.blocks[5].kind), ("  keep   this\nspacing", &Kind::Preformatted));
        assert!(!texts.iter().any(|t| t.contains("Secret") || t.contains("Gone") || t.contains("not text") || t.contains("no")));
        assert_eq!(doc.blocks[6].kind, Kind::Image(0));
        assert_eq!((doc.images[0].source.as_str(), doc.images[0].alt.as_str()), ("cat.png", "A cat"));
        assert_eq!(doc.blocks[7].kind, Kind::Rule);
        assert_eq!(texts[8], "café © → 5 < 6");
    }

    #[test]
    fn survives_messy_html() {
        // Unclosed tags, stray ends, a lone "<", uppercase, odd quoting.
        let doc = parse("<P CLASS=x>one <B>two</p><p>three</i> 4 < 5 <a href='a b'>link</A><td>cell<td>cell</table></div>");
        let texts: Vec<String> = doc.blocks.iter().map(Block::text).collect();
        assert_eq!(texts[0], "one two");
        assert!(texts[1].starts_with("three 4 < 5 link"), "{texts:?}");
        assert_eq!(doc.links, ["a b"]);
    }

    #[test]
    fn shows_just_the_main_content_if_the_page_says() {
        let doc = parse("<nav><a href='/'>Home</a></nav><div role=main><h1>Article</h1><p>Text.</p></div><footer>Contact</footer>");
        let texts: Vec<String> = doc.blocks.iter().map(Block::text).collect();
        assert_eq!(texts, ["Article", "Text."]);
        let doc = parse("<nav>Menu</nav><main><p>Body</p></main>");
        assert_eq!(doc.blocks.iter().map(Block::text).collect::<Vec<_>>(), ["Body"]);
        // Without one, everything shows.
        assert_eq!(parse("<nav>Menu</nav><p>Body</p>").blocks.len(), 2);
        // But not drop-down menus and the like.
        let doc = parse("<div class='vector-dropdown-content'><ul><li>Deutsch</li></ul></div><p>Body<span class=mw-editsection>[edit]</span></p>");
        assert_eq!(doc.blocks.iter().map(Block::text).collect::<Vec<_>>(), ["Body"]);
        let doc = parse(
            "<main><div class='vector-page-toolbar'><ul><li><a href='/talk'>Talk</a></li></ul></div><div class='vector-column-end'><div class='vector-pinnable-header'>Appearance</div></div><p>Text</p></main>",
        );
        assert_eq!(doc.blocks.iter().map(Block::text).collect::<Vec<_>>(), ["Text"]);
    }

    #[test]
    fn finds_pictures() {
        let doc = parse(
            r#"<p>Text <img src="icon.png" width=16 height=16 alt="i"> more <a href="/big"><img data-src="real.jpg" src="data:image/gif;base64,R0lG" width="640" height="480"></a></p>
            <img srcset="small.webp 1x, large.webp 2x">"#,
        );
        // The icon stays as its words, in the text.
        assert_eq!(doc.blocks[0].text(), "Text [i] more");
        assert_eq!(doc.images.len(), 2);
        assert_eq!((doc.images[0].source.as_str(), doc.images[0].width, doc.images[0].link), ("real.jpg", Some(640), Some(0)));
        assert_eq!(doc.images[1].source, "small.webp");
        assert_eq!(doc.blocks[1].kind, Kind::Image(0));
    }

    #[test]
    fn reads_forms() {
        let doc = parse(
            r#"<form action="/search" method="GET"><input type=hidden name=t value="x&amp;y"><label>Find</label> <input name=q placeholder="Search…" value="cats">
            <select name=lang><option value=en>English<option value=fr selected>French</select><input type=checkbox name=safe checked>
            <textarea name=note>Hello &lt;there&gt;</textarea><button>Go <b>now</b></button></form>
            <form method=post action="https://example.com/login"><input type=password name=pw><input type=submit value="Sign in"></form>
            <input name=outside>"#,
        );
        let forms: Vec<(&str, bool)> = doc.forms.iter().map(|f| (f.action.as_str(), f.post)).collect();
        assert_eq!(forms, [("/search", false), ("https://example.com/login", true)]);
        let fields: Vec<(&str, Control, &str)> = doc.fields.iter().map(|f| (f.name.as_str(), f.control, f.value.as_str())).collect();
        assert_eq!(
            fields,
            [
                ("t", Control::Hidden, "x&y"),
                ("q", Control::Text { secret: false }, "cats"),
                ("lang", Control::Choice, "fr"),
                ("safe", Control::Check, "on"),
                ("note", Control::Text { secret: false }, "Hello <there>"),
                ("", Control::Submit, ""),
                ("pw", Control::Text { secret: true }, ""),
                ("", Control::Submit, "Sign in"),
            ]
        );
        assert_eq!((doc.fields[1].hint.as_str(), doc.fields[5].hint.as_str(), doc.fields[7].hint.as_str()), ("Search…", "Go now", "Sign in"));
        // The label, then a block for each box and button.
        let kinds: Vec<&Kind> = doc.blocks.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds, [&Kind::Paragraph, &Kind::Field(1), &Kind::Field(4), &Kind::Field(5), &Kind::Field(6), &Kind::Field(7)]);
        assert_eq!(doc.blocks[0].text(), "Find");
        // The button's words aren't page text too.
        assert!(!doc.blocks.iter().any(|b| b.text().contains("now")));
        // A search box outside the main content stays.
        let doc = parse("<header><form action=/s><input name=q></form></header><main><p>Article</p></main><footer><form><input name=email></form></footer>");
        let kinds: Vec<&Kind> = doc.blocks.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds, [&Kind::Field(0), &Kind::Paragraph]);
    }

    #[test]
    fn shows_buttons_for_scripts() {
        let doc = parse("<p>Count: 0</p><button onclick='go()'>Add <b>one</b></button><input type=button value=Reset><form><button type=button>Inside</button></form>");
        let buttons: Vec<(&str, Control, usize)> = doc.fields.iter().map(|f| (f.hint.as_str(), f.control, f.form)).collect();
        assert_eq!(buttons, [("Add one", Control::Button, NO_FORM), ("Reset", Control::Button, NO_FORM), ("Inside", Control::Button, 0)]);
        assert!(!doc.blocks.iter().any(|b| b.text().contains("one")));
        assert!(doc.fields.iter().all(|f| f.node.is_some()));
    }

    #[test]
    fn buttons_show_only_their_shown_words() {
        // (Wikipedia's contents: an icon's button whose words are for
        // screen readers only, hidden as its style sheet does.)
        let tree = dom::parse(
            "<style>.icon-only span + span { display: block; clip: rect(1px, 1px, 1px, 1px); width: 1px; height: 1px; margin: -1px; \
             border: 0; padding: 0; overflow: hidden; position: absolute !important }</style>\
             <button class=icon-only><span class=icon></span><span>Toggle Evolution subsection</span></button>\
             <button>Add <span style='display:none'>secretly</span>one</button>             <button aria-label='Hide Contents'>hide</button><button class=icon-only aria-label='Menu'><span></span></button>",
        );
        let styles = crate::css::compute(&tree, &[], &crate::css::Env { width: 1000.0, height: 700.0, dark: false });
        let doc = document_whole(&tree, &styles);
        let labels: Vec<&str> = doc.fields.iter().map(|f| f.hint.as_str()).collect();
        // (`aria-label`s are for screen readers: Chrome shows the words.)
        assert_eq!(labels, ["", "Add one", "hide", ""]);
    }

    #[test]
    fn draws_with_style_sheets() {
        let tree = dom::parse(
            "<style>body { background: #fafafa; color: #222 } .menu li { display: inline } .hide { display: none } \
             .c { text-align: center; color: red; background: #eee } .big { font-size: 30px } em { font-style: normal }</style>\
             <ul class=menu><li>Home</li><li>About</li></ul><p class=hide>gone</p><p class=c>Centred <em>plain</em></p>\
             <div class=big>Big</div><img src=x.png style='display: none'>",
        );
        let env = crate::css::Env { width: 1000.0, height: 700.0, dark: false };
        let styles = crate::css::compute(&tree, &[], &env);
        let doc = document_styled(&tree, Some(&styles));
        assert!(doc.styled);
        assert_eq!((doc.background, doc.color), (Some(0xFAFAFA), Some(0x222222)));
        let texts: Vec<String> = doc.blocks.iter().map(Block::text).collect();
        assert_eq!(texts, ["Home About", "Centred plain", "Big"]);
        assert_eq!((doc.blocks[1].align, doc.blocks[1].background), (Align::Center, Some(0xEEEEEE)));
        assert!(doc.blocks[1].runs.iter().all(|r| r.color == Some(0xFF0000) && !r.italic));
        assert_eq!(doc.blocks[2].size, Some(30.0));
        assert!(doc.images.is_empty(), "a hidden picture isn't fetched");
    }

    #[test]
    fn finds_refreshes_and_bases() {
        let doc = parse(r#"<head><base href="https://example.com/x/"><meta http-equiv="Refresh" content="0; URL='/next'"></head>"#);
        assert_eq!(doc.base.as_deref(), Some("https://example.com/x/"));
        assert_eq!(doc.refresh.as_deref(), Some("/next"));
    }
}
