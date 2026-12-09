//! Reading HTML into a [`Document`]: blocks of styled text, the way a
//! reader view shows a page. It isn't a full HTML parser: tags are read as
//! they come, with a stack of open elements to know what's bold, what's a
//! link, how deep a list is, and what's hidden. Scripts, style sheets, and
//! anything marked hidden are skipped; there's no CSS. Forms are kept: their
//! boxes to type in and their buttons (each a block of its own), and what
//! the rest of their fields send.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What kind of block a piece of the page is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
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
}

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
}

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Which of the document's links it's part of.
    pub link: Option<usize>,
    /// It stands for a picture (its description).
    pub image: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    pub runs: Vec<Run>,
    /// How deep in lists and in quotations it is.
    pub depth: u8,
    pub quote: u8,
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
    /// Each link's address, as written.
    pub links: Vec<String>,
    pub images: Vec<Picture>,
    /// Where `<base href>` says links are relative to.
    pub base: Option<String>,
    /// Where a `<meta http-equiv="refresh">` sends the reader at once.
    pub refresh: Option<String>,
    /// What the page says it's about (`<meta name="description">`).
    pub description: Option<String>,
    pub forms: Vec<Form>,
    pub fields: Vec<Field>,
}

/// Elements that never have an end tag.
const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"];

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

struct Builder {
    document: Document,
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
}

impl Builder {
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
            let block = Block { kind, runs, depth: self.depth(), quote: self.quote };
            self.push_block(block);
        }
    }

    fn push_block(&mut self, block: Block) {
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
        self.document.fields.push(Field { form, name: name.to_string(), control, value, hint, checked });
        let index = self.document.fields.len() - 1;
        if matches!(control, Control::Text { .. } | Control::Submit) && self.hidden == 0 {
            let kind = if self.runs.iter().any(|r| !r.text.trim().is_empty()) { Kind::Paragraph } else { self.kind.clone() };
            self.flush();
            let block = Block { kind: Kind::Field(index), runs: Vec::new(), depth: self.depth(), quote: self.quote };
            self.push_block(block);
            self.kind = kind;
        }
        Some(index)
    }

    /// A form's fields, which count even where they're not shown.
    fn form_field(&mut self, name: &str, attributes: &[(String, String)], hidden_here: bool) {
        let attribute = |key: &str| attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        let field_name = attribute("name").unwrap_or("");
        let value = attribute("value").map(decode_entities).unwrap_or_default();
        let hint = attribute("placeholder").or_else(|| attribute("aria-label")).or_else(|| attribute("title")).map(decode_entities).unwrap_or_default();
        let hidden = hidden_here || self.hidden > 0;
        match name {
            "input" => {
                let kind = attribute("type").unwrap_or("text").to_ascii_lowercase();
                let control = match kind.as_str() {
                    "hidden" => Control::Hidden,
                    "submit" | "image" => Control::Submit,
                    "checkbox" | "radio" => Control::Check,
                    "button" | "reset" | "file" => return,
                    "password" => Control::Text { secret: true },
                    _ => Control::Text { secret: false },
                };
                let control = if hidden && control != Control::Check { Control::Hidden } else { control };
                let (value, hint) = match (control, kind.as_str()) {
                    (Control::Submit, "image") => (value, attribute("alt").map(decode_entities).unwrap_or_else(|| String::from("Submit"))),
                    (Control::Submit, _) if value.is_empty() => (String::from("Submit"), String::from("Submit")),
                    (Control::Submit, _) => (value.clone(), value),
                    (Control::Check, _) if value.is_empty() => (String::from("on"), hint),
                    _ => (value, hint),
                };
                self.add_field(field_name, control, value, hint, attribute("checked").is_some());
            }
            "button" => {
                let kind = attribute("type").unwrap_or("submit").to_ascii_lowercase();
                if kind == "submit" && !hidden {
                    let label = attribute("aria-label").or_else(|| attribute("title")).map(decode_entities).unwrap_or_default();
                    self.button = self.add_field(field_name, Control::Submit, value, label, false);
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
                        self.document.fields[field].value = decode_entities(value);
                        self.choice = Some((field, chosen || selected));
                    }
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        if self.hidden > 0 || text.is_empty() {
            return;
        }
        let text = decode_entities(text);
        let text = if self.pre > 0 {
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
        self.push_run(text, false);
    }

    fn push_run(&mut self, text: String, image: bool) {
        let style = (self.bold > 0, self.italic > 0 || image, self.code > 0 || self.pre > 0, self.link);
        if let Some(last) = self.runs.last_mut()
            && (last.bold, last.italic, last.code, last.link) == style
            && last.image == image
        {
            last.text.push_str(&text);
            return;
        }
        self.runs.push(Run { text, bold: style.0, italic: style.1, code: style.2, link: style.3, image });
    }

    fn start(&mut self, name: &str, attributes: &[(String, String)]) {
        let attribute = |key: &str| attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        if self.form.is_some() && matches!(name, "input" | "button" | "textarea" | "select" | "option") {
            let style = attribute("style").unwrap_or("").to_ascii_lowercase().replace(' ', "");
            let hidden_here = attribute("hidden").is_some() || style.contains("display:none");
            self.form_field(name, attributes, hidden_here);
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
            || attribute("aria-hidden") == Some("true")
            || style.contains("display:none")
            || style.contains("visibility:hidden")
            || CHROME.iter().any(|word| marked.contains(word));
        if HIDDEN.contains(&name) || (hidden_here && !VOID.contains(&name)) {
            self.stack.push((name.to_string(), Effect::Hidden));
            self.hidden += 1;
            return;
        }
        let mut effect = Effect::Nothing;
        if BLOCKS.contains(&name) {
            self.flush();
            effect = Effect::Block;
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
                    && let Some(content) = attribute("content").map(|c| collapse(&decode_entities(c)))
                    && !content.is_empty()
                {
                    self.document.description = Some(content);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.kind = Kind::Heading(name.as_bytes()[1] - b'0'),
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
                let alt = attribute("alt").map(|a| decode_entities(a.trim())).unwrap_or_default();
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
                // Icons stay as their words, if any.
                let small = match (width, height) {
                    (Some(w), Some(h)) => w <= 40 && h <= 40,
                    (Some(side), None) | (None, Some(side)) => side <= 24,
                    (None, None) => false,
                };
                match source {
                    Some(source) if !small => {
                        // Its own block; text around it carries on after.
                        let kind = if self.runs.iter().any(|r| !r.text.trim().is_empty()) { Kind::Paragraph } else { self.kind.clone() };
                        self.flush();
                        self.document.images.push(Picture { source: decode_entities(source), alt, width, height, link: self.link });
                        let block = Block { kind: Kind::Image(self.document.images.len() - 1), runs: Vec::new(), depth: self.depth(), quote: self.quote };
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
                    self.document.links.push(decode_entities(href));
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
                self.document.forms.push(Form { action: attribute("action").map(decode_entities).unwrap_or_default(), post });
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
    let mut builder = Builder {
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
    };
    let bytes = html.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let Some(offset) = html[at..].find('<') else {
            builder.text(&html[at..]);
            break;
        };
        builder.text(&html[at..at + offset]);
        at += offset;
        let rest = &html[at..];
        if rest.starts_with("<!--") {
            at += rest.find("-->").map_or(rest.len(), |end| end + 3);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            at += rest.find('>').map_or(rest.len(), |end| end + 1);
            continue;
        }
        let closing = rest.starts_with("</");
        let name_start = if closing { 2 } else { 1 };
        let name_length = rest[name_start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == ':')).unwrap_or(rest.len() - name_start);
        if name_length == 0 || !rest.as_bytes()[name_start].is_ascii_alphabetic() {
            builder.text("<");
            at += 1;
            continue;
        }
        let name = rest[name_start..name_start + name_length].to_ascii_lowercase();
        let (attributes, length) = attributes(&rest[name_start + name_length..]);
        at += name_start + name_length + length;
        if closing {
            builder.end(&name);
            continue;
        }
        builder.start(&name, &attributes);
        // These hold raw text up to their end tag, not more tags.
        if matches!(name.as_str(), "script" | "style" | "title" | "textarea" | "xmp" | "noembed") {
            let end_tag = format!("</{name}");
            let rest = &html[at..];
            let end = find_ignoring_case(rest, &end_tag).unwrap_or(rest.len());
            if name == "title" && builder.document.title.is_empty() {
                builder.document.title = collapse(&decode_entities(&rest[..end]));
            }
            if name == "textarea"
                && let Some(field) = builder.text_area.take()
            {
                builder.document.fields[field].value = decode_entities(&rest[..end]);
            }
            at += end;
        }
        // A button's label is the words in it (if it didn't have one).
        if name == "button"
            && let Some(field) = builder.button.take()
        {
            let rest = &html[at..];
            let end = find_ignoring_case(rest, "</button").unwrap_or(0);
            let words = collapse(&decode_entities(&strip_tags(&rest[..end])));
            let field = &mut builder.document.fields[field];
            if field.hint.is_empty() {
                field.hint = if words.is_empty() { String::from("Submit") } else { words };
            }
        }
    }
    builder.flush();
    // A page that says where its main content is shows just that, like a
    // reader view: not its menus, sidebars and footers.
    // (Search boxes stay, wherever they are.)
    let mut document = builder.document;
    if builder.in_main.iter().any(|&main| main) {
        let mut keep = builder.in_main.iter().zip(&builder.search);
        document.blocks.retain(|_| keep.next().is_some_and(|(&main, &search)| main || search));
    }
    document
}

/// Text without its tags.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' => {
                inside = false;
                out.push(' ');
            }
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

/// Reads a tag's attributes, up to and including its `>`. Returns them
/// (names in lowercase, values decoded later) and how much was read.
fn attributes(text: &str) -> (Vec<(String, String)>, usize) {
    let bytes = text.as_bytes();
    let mut list = Vec::new();
    let mut at = 0;
    loop {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            at += 1;
        }
        if at >= bytes.len() {
            return (list, at);
        }
        if bytes[at] == b'>' {
            return (list, at + 1);
        }
        let start = at;
        while at < bytes.len() && !bytes[at].is_ascii_whitespace() && !matches!(bytes[at], b'=' | b'>' | b'/') {
            at += 1;
        }
        let name = text[start..at].to_ascii_lowercase();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let mut value = String::new();
        if at < bytes.len() && bytes[at] == b'=' {
            at += 1;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if at < bytes.len() && (bytes[at] == b'"' || bytes[at] == b'\'') {
                let quote = bytes[at];
                let end = text[at + 1..].find(quote as char).map_or(bytes.len(), |e| at + 1 + e);
                value = text[at + 1..end].to_string();
                at = (end + 1).min(bytes.len());
            } else {
                let start = at;
                while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b'>' {
                    at += 1;
                }
                value = text[start..at].to_string();
            }
        }
        if name.is_empty() {
            at += 1;
        } else {
            list.push((name, value));
        }
    }
}

fn find_ignoring_case(haystack: &str, needle: &str) -> Option<usize> {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    (0..h.len().saturating_sub(n.len() - 1)).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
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
        assert_eq!(doc.forms, [Form { action: String::from("/search"), post: false }, Form { action: String::from("https://example.com/login"), post: true }]);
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
    fn finds_refreshes_and_bases() {
        let doc = parse(r#"<head><base href="https://example.com/x/"><meta http-equiv="Refresh" content="0; URL='/next'"></head>"#);
        assert_eq!(doc.base.as_deref(), Some("https://example.com/x/"));
        assert_eq!(doc.refresh.as_deref(), Some("/next"));
    }
}
