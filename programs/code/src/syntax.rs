//! Syntax colouring: each line cut into spans of keywords, strings,
//! comments and so on, by a small lexer per kind of language. What a line
//! starts inside (a block comment, a string that goes on) comes from the
//! line before, as a `State`.

use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    /// Macros, preprocessor lines, decorators and attributes.
    Macro,
    /// true, false, null, constants and variables like $x.
    Constant,
    /// Markup tags, and CSS selectors' element names.
    Tag,
    /// Markup attributes, CSS properties and keys in config files.
    Attribute,
    /// Headings and sections.
    Heading,
}

/// A coloured part of a line: byte range and kind.
pub type Span = (usize, usize, Kind);

/// What a line starts inside.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct State {
    mode: u8,
    data: u8,
}

/// A block comment; `data` is how deeply nested (Rust nests them).
const BLOCK: u8 = 1;
/// A string that goes on to the next line; `data` is its quote.
const STRING: u8 = 2;
/// A string in three quotes; `data` is the quote.
const TRIPLE: u8 = 3;
/// A Rust raw string; `data` is how many #s close it.
const RAW: u8 = 4;
const MARKUP_COMMENT: u8 = 5;
/// Inside a markup tag; `data` is the quote of a value that goes on.
const IN_TAG: u8 = 6;
const FENCE: u8 = 7;
/// CSS inside braces (`data` deep); with BLOCK, `data` keeps the depth.
const DECLARATIONS: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Languages with C's look: keywords, strings, comments.
    CLike,
    Markup,
    Css,
    Markdown,
    Json,
    Toml,
    Ini,
    Yaml,
    Plain,
}

pub struct Lang {
    pub name: &'static str,
    pub family: Family,
    pub line_comment: &'static [&'static str],
    pub block_comment: Option<(&'static str, &'static str)>,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    constants: &'static [&'static str],
    quotes: &'static [u8],
    flags: u32,
}

/// Block comments nest (Rust).
const NESTED: u32 = 1;
/// Words starting with a capital are types (Rust, Java, C#, TypeScript).
const CAPITAL_TYPES: u32 = 2;
/// `#` at the start of a line is the preprocessor (C, C++, C#).
const PREPROCESSOR: u32 = 4;
/// `#[...]` attributes, `name!` macros, 'a lifetimes and raw strings (Rust).
const RUST: u32 = 8;
/// `@name` decorators and annotations.
const DECORATORS: u32 = 16;
/// Strings in three quotes (Python).
const TRIPLE_QUOTES: u32 = 32;
/// `` `templates` `` that go over lines (JavaScript).
const TEMPLATES: u32 = 64;
/// `$name` variables (shells).
const DOLLARS: u32 = 128;
/// Keywords in any case (PowerShell).
const ANY_CASE: u32 = 256;
/// Strings go on to the next line (Rust's do; C's with a backslash).
const LONG_STRINGS: u32 = 512;
/// String prefixes like r"", b"", f"" (Python).
const PREFIXES: u32 = 1024;

macro_rules! lang {
    ($name:expr, $family:expr, $line:expr, $block:expr, $keywords:expr, $types:expr, $constants:expr, $quotes:expr, $flags:expr) => {
        Lang { name: $name, family: $family, line_comment: $line, block_comment: $block, keywords: $keywords, types: $types, constants: $constants, quotes: $quotes, flags: $flags }
    };
}

static RUST_LANG: Lang = lang!(
    "Rust",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
        "return", "self", "Self", "static", "struct", "super", "trait", "type", "unsafe", "use", "where", "while", "yield", "union", "macro_rules",
    ],
    &["i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64", "bool", "char", "str"],
    &["true", "false"],
    b"\"",
    NESTED | CAPITAL_TYPES | RUST | LONG_STRINGS
);

const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern", "for", "goto", "if", "inline", "register", "restrict", "return", "sizeof", "static", "struct",
    "switch", "typedef", "union", "volatile", "while", "_Alignas", "_Alignof", "_Atomic", "_Noreturn", "_Static_assert", "_Thread_local",
];
const C_TYPES: &[&str] = &[
    "char", "double", "float", "int", "long", "short", "signed", "unsigned", "void", "_Bool", "bool", "size_t", "ssize_t", "ptrdiff_t", "intptr_t", "uintptr_t", "int8_t", "int16_t", "int32_t",
    "int64_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "wchar_t", "FILE",
];

static C_LANG: Lang = lang!("C", Family::CLike, &["//"], Some(("/*", "*/")), C_KEYWORDS, C_TYPES, &["true", "false", "NULL"], b"\"'", PREPROCESSOR);

static CPP_LANG: Lang = lang!(
    "C++",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    &[
        "auto", "break", "case", "catch", "class", "const", "consteval", "constexpr", "constinit", "const_cast", "continue", "co_await", "co_return", "co_yield", "decltype", "default", "delete", "do",
        "dynamic_cast", "else", "enum", "explicit", "export", "extern", "final", "for", "friend", "goto", "if", "inline", "mutable", "namespace", "new", "noexcept", "operator", "override", "private",
        "protected", "public", "reinterpret_cast", "requires", "return", "sizeof", "static", "static_assert", "static_cast", "struct", "switch", "template", "this", "thread_local", "throw", "try",
        "typedef", "typeid", "typename", "union", "using", "virtual", "volatile", "while", "concept", "alignas", "alignof",
    ],
    C_TYPES,
    &["true", "false", "nullptr", "NULL"],
    b"\"'",
    PREPROCESSOR | CAPITAL_TYPES
);

static PYTHON_LANG: Lang = lang!(
    "Python",
    Family::CLike,
    &["#"],
    None,
    &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
        "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "match", "case", "self", "cls",
    ],
    &["int", "float", "str", "bool", "list", "dict", "set", "tuple", "bytes", "bytearray", "object", "type", "complex", "frozenset", "range"],
    &["True", "False", "None"],
    b"\"'",
    DECORATORS | TRIPLE_QUOTES | PREFIXES | CAPITAL_TYPES
);

const JS_KEYWORDS: &[&str] = &[
    "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "export", "extends", "finally", "for", "function", "if", "import", "in", "instanceof",
    "let", "new", "return", "super", "switch", "this", "throw", "try", "typeof", "var", "void", "while", "with", "yield", "async", "await", "of", "static", "get", "set", "from", "as",
    // TypeScript's own.
    "interface", "type", "enum", "implements", "namespace", "declare", "abstract", "private", "protected", "public", "readonly", "keyof", "infer", "is", "satisfies",
];

static JS_LANG: Lang = lang!(
    "JavaScript",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    JS_KEYWORDS,
    &["number", "string", "boolean", "object", "symbol", "bigint", "any", "unknown", "never"],
    &["true", "false", "null", "undefined", "NaN", "Infinity"],
    b"\"'`",
    TEMPLATES | DECORATORS | CAPITAL_TYPES | DOLLARS
);

static TS_LANG: Lang = lang!(
    "TypeScript",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    JS_KEYWORDS,
    &["number", "string", "boolean", "object", "symbol", "bigint", "any", "unknown", "never", "void"],
    &["true", "false", "null", "undefined", "NaN", "Infinity"],
    b"\"'`",
    TEMPLATES | DECORATORS | CAPITAL_TYPES | DOLLARS
);

static GO_LANG: Lang = lang!(
    "Go",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    &[
        "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range", "return",
        "select", "struct", "switch", "type", "var",
    ],
    &[
        "bool", "byte", "complex64", "complex128", "error", "float32", "float64", "int", "int8", "int16", "int32", "int64", "rune", "string", "uint", "uint8", "uint16", "uint32", "uint64", "uintptr",
        "any",
    ],
    &["true", "false", "nil", "iota"],
    b"\"'`",
    TEMPLATES
);

static JAVA_LANG: Lang = lang!(
    "Java",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    &[
        "abstract", "assert", "break", "case", "catch", "class", "const", "continue", "default", "do", "else", "enum", "extends", "final", "finally", "for", "goto", "if", "implements", "import",
        "instanceof", "interface", "native", "new", "package", "private", "protected", "public", "return", "static", "strictfp", "super", "switch", "synchronized", "this", "throw", "throws",
        "transient", "try", "volatile", "while", "var", "record", "sealed", "permits", "yield",
    ],
    &["boolean", "byte", "char", "double", "float", "int", "long", "short", "void"],
    &["true", "false", "null"],
    b"\"'",
    DECORATORS | CAPITAL_TYPES
);

static CSHARP_LANG: Lang = lang!(
    "C#",
    Family::CLike,
    &["//"],
    Some(("/*", "*/")),
    &[
        "abstract", "as", "base", "break", "case", "catch", "checked", "class", "const", "continue", "default", "delegate", "do", "else", "enum", "event", "explicit", "extern", "finally", "fixed",
        "for", "foreach", "goto", "if", "implicit", "in", "interface", "internal", "is", "lock", "namespace", "new", "operator", "out", "override", "params", "private", "protected", "public",
        "readonly", "ref", "return", "sealed", "sizeof", "stackalloc", "static", "struct", "switch", "this", "throw", "try", "typeof", "unchecked", "unsafe", "using", "virtual", "volatile",
        "while", "var", "async", "await", "get", "set", "value", "yield", "record", "init", "where",
    ],
    &["bool", "byte", "char", "decimal", "double", "float", "int", "long", "object", "sbyte", "short", "string", "uint", "ulong", "ushort", "void", "dynamic"],
    &["true", "false", "null"],
    b"\"'",
    PREPROCESSOR | CAPITAL_TYPES
);

static SHELL_LANG: Lang = lang!(
    "Shell",
    Family::CLike,
    &["#"],
    None,
    &[
        "if", "then", "else", "elif", "fi", "case", "esac", "for", "while", "until", "do", "done", "in", "function", "return", "local", "export", "readonly", "declare", "unset", "shift", "exit",
        "break", "continue", "select", "time", "echo", "printf", "cd", "read", "test", "source", "eval", "exec", "trap", "set",
    ],
    &[],
    &["true", "false"],
    b"\"'",
    DOLLARS
);

static POWERSHELL_LANG: Lang = lang!(
    "PowerShell",
    Family::CLike,
    &["#"],
    Some(("<#", "#>")),
    &[
        "begin", "break", "catch", "class", "continue", "data", "do", "dynamicparam", "else", "elseif", "end", "enum", "exit", "filter", "finally", "for", "foreach", "from", "function", "hidden",
        "if", "in", "param", "process", "return", "static", "switch", "throw", "trap", "try", "until", "using", "while",
    ],
    &[],
    &["$true", "$false", "$null"],
    b"\"'",
    DOLLARS | ANY_CASE
);

static JSON_LANG: Lang = lang!("JSON", Family::Json, &[], None, &[], &[], &["true", "false", "null"], b"\"", 0);
static TOML_LANG: Lang = lang!("TOML", Family::Toml, &["#"], None, &[], &[], &["true", "false"], b"\"'", 0);
static INI_LANG: Lang = lang!("INI", Family::Ini, &[";", "#"], None, &[], &[], &["true", "false", "yes", "no", "on", "off"], b"\"'", 0);
static YAML_LANG: Lang = lang!("YAML", Family::Yaml, &["#"], None, &[], &[], &["true", "false", "yes", "no", "null", "~"], b"\"'", 0);
static HTML_LANG: Lang = lang!("HTML", Family::Markup, &[], Some(("<!--", "-->")), &[], &[], &[], b"\"'", 0);
static XML_LANG: Lang = lang!("XML", Family::Markup, &[], Some(("<!--", "-->")), &[], &[], &[], b"\"'", 0);
static CSS_LANG: Lang = lang!("CSS", Family::Css, &[], Some(("/*", "*/")), &[], &[], &[], b"\"'", 0);
static MARKDOWN_LANG: Lang = lang!("Markdown", Family::Markdown, &[], Some(("<!--", "-->")), &[], &[], &[], b"", 0);
pub static PLAIN: Lang = lang!("Plain text", Family::Plain, &[], None, &[], &[], &[], b"", 0);

/// The language a file's name says it's in.
pub fn for_file(name: &str) -> &'static Lang {
    let lower = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let extension = lower.rsplit_once('.').map_or("", |(_, e)| e);
    match extension {
        "rs" => &RUST_LANG,
        "c" | "h" => &C_LANG,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ino" => &CPP_LANG,
        "py" | "pyw" | "pyi" => &PYTHON_LANG,
        "js" | "mjs" | "cjs" | "jsx" => &JS_LANG,
        "ts" | "tsx" | "mts" | "cts" => &TS_LANG,
        "go" => &GO_LANG,
        "java" => &JAVA_LANG,
        "cs" => &CSHARP_LANG,
        "sh" | "bash" | "zsh" => &SHELL_LANG,
        "ps1" | "psm1" | "psd1" => &POWERSHELL_LANG,
        "json" | "jsonc" => &JSON_LANG,
        "toml" | "lock" => &TOML_LANG,
        "ini" | "cfg" | "conf" | "inf" | "properties" => &INI_LANG,
        "yml" | "yaml" => &YAML_LANG,
        "html" | "htm" | "xhtml" => &HTML_LANG,
        "xml" | "svg" | "xaml" | "plist" => &XML_LANG,
        "css" => &CSS_LANG,
        "md" | "markdown" => &MARKDOWN_LANG,
        _ if lower == "makefile" || lower == ".bashrc" || lower == ".profile" => &SHELL_LANG,
        _ => &PLAIN,
    }
}

/// Whether Code should open a file of this name (rather than Notes).
pub fn is_code(name: &str) -> bool {
    !core::ptr::eq(for_file(name), &PLAIN) && !core::ptr::eq(for_file(name), &MARKDOWN_LANG)
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// Colours one line, starting in `state`. Returns the state the next line
/// starts in.
pub fn line(lang: &Lang, text: &str, state: State, out: &mut Vec<Span>) -> State {
    out.clear();
    let mut l = Lexer { lang, s: text.as_bytes(), out, at: 0 };
    match lang.family {
        Family::CLike => l.c_like(state),
        Family::Markup => l.markup(state),
        Family::Css => l.css(state),
        Family::Markdown => l.markdown(state),
        Family::Json | Family::Toml | Family::Ini | Family::Yaml => l.config(state),
        Family::Plain => State::default(),
    }
}

struct Lexer<'a> {
    lang: &'a Lang,
    s: &'a [u8],
    out: &'a mut Vec<Span>,
    at: usize,
}

impl Lexer<'_> {
    fn peek(&self, offset: usize) -> u8 {
        *self.s.get(self.at + offset).unwrap_or(&0)
    }

    fn rest(&self) -> &[u8] {
        &self.s[self.at.min(self.s.len())..]
    }

    fn starts(&self, what: &str) -> bool {
        self.rest().starts_with(what.as_bytes())
    }

    fn emit(&mut self, start: usize, kind: Kind) {
        if self.at > start && kind != Kind::Plain {
            self.out.push((start, self.at, kind));
        }
    }

    /// Takes the rest of the line as `kind`.
    fn take_rest(&mut self, kind: Kind) {
        let start = self.at;
        self.at = self.s.len();
        self.emit(start, kind);
    }

    /// Takes everything up to and including `end`; true if it was found.
    fn until(&mut self, end: &str, kind: Kind) -> bool {
        let start = self.at;
        match self.rest().windows(end.len()).position(|w| w == end.as_bytes()) {
            Some(i) => {
                self.at += i + end.len();
                self.emit(start, kind);
                true
            }
            None => {
                self.at = self.s.len();
                self.emit(start, kind);
                false
            }
        }
    }

    /// A quoted string from just after its opening quote; true if it
    /// closed on this line.
    fn string_body(&mut self, start: usize, quote: u8) -> bool {
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if c == b'\\' && quote != b'\'' || c == b'\\' && self.lang.family != Family::Toml {
                self.at += 2;
                continue;
            }
            self.at += 1;
            if c == quote {
                self.at = self.at.min(self.s.len());
                self.emit(start, Kind::String);
                return true;
            }
        }
        self.at = self.s.len();
        self.emit(start, Kind::String);
        false
    }

    /// A string in three quotes, from just after them.
    fn triple_body(&mut self, start: usize, quote: u8) -> bool {
        let close = [quote; 3];
        while self.at < self.s.len() {
            if self.s[self.at] == b'\\' {
                self.at += 2;
                continue;
            }
            if self.rest().starts_with(&close) {
                self.at += 3;
                self.emit(start, Kind::String);
                return true;
            }
            self.at += 1;
        }
        self.at = self.s.len();
        self.emit(start, Kind::String);
        false
    }

    /// A block comment's body; `depth` counts nesting. Returns the depth
    /// still open at the end of the line (0 if it closed).
    fn block_body(&mut self, start: usize, mut depth: u8) -> u8 {
        let (open, close) = self.lang.block_comment.unwrap_or(("/*", "*/"));
        let nested = self.lang.flags & NESTED != 0;
        while self.at < self.s.len() {
            if self.starts(close) {
                self.at += close.len();
                depth -= 1;
                if depth == 0 {
                    self.emit(start, Kind::Comment);
                    return 0;
                }
            } else if nested && self.starts(open) {
                self.at += open.len();
                depth = depth.saturating_add(1);
            } else {
                self.at += 1;
            }
        }
        self.emit(start, Kind::Comment);
        depth
    }

    fn number(&mut self) {
        let start = self.at;
        while self.at < self.s.len() {
            let c = self.s[self.at];
            let exponent = matches!(c, b'+' | b'-') && matches!(self.s[self.at - 1], b'e' | b'E') && !self.s[start..self.at].starts_with(b"0x");
            if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' && self.peek(1).is_ascii_digit() || exponent {
                self.at += 1;
            } else {
                break;
            }
        }
        self.emit(start, Kind::Number);
    }

    /// A word from here; returns where it started (the word is
    /// `self.s[start..self.at]`).
    fn word(&mut self) -> usize {
        let start = self.at;
        while self.at < self.s.len() && (is_ident(self.s[self.at]) || self.lang.flags & TEMPLATES != 0 && self.s[self.at] == b'$') {
            self.at += 1;
        }
        start
    }

    fn is_listed(&self, list: &[&str], word: &[u8]) -> bool {
        if self.lang.flags & ANY_CASE != 0 {
            list.iter().any(|k| k.as_bytes().eq_ignore_ascii_case(word))
        } else {
            list.iter().any(|k| k.as_bytes() == word)
        }
    }

    /// The next character that isn't a space, after the current one.
    fn next_visible(&self) -> u8 {
        self.rest().iter().copied().find(|&c| c != b' ' && c != b'\t').unwrap_or(0)
    }

    fn c_like(&mut self, state: State) -> State {
        let flags = self.lang.flags;
        // Carry on with whatever the line before left open.
        match state.mode {
            BLOCK => {
                let depth = self.block_body(0, state.data);
                if depth > 0 {
                    return State { mode: BLOCK, data: depth };
                }
            }
            STRING => {
                let quote = state.data;
                if !self.string_body(0, quote) && (flags & LONG_STRINGS != 0 || quote == b'`' || self.s.ends_with(b"\\")) {
                    return state;
                }
            }
            TRIPLE => {
                if !self.triple_body(0, state.data) {
                    return state;
                }
            }
            RAW => {
                let close: Vec<u8> = core::iter::once(b'"').chain(core::iter::repeat_n(b'#', state.data as usize)).collect();
                match self.rest().windows(close.len()).position(|w| w == close.as_slice()) {
                    Some(i) => {
                        self.at = i + close.len();
                        self.emit(0, Kind::String);
                    }
                    None => {
                        self.take_rest(Kind::String);
                        return state;
                    }
                }
            }
            _ => {}
        }
        let first_visible = self.s.iter().position(|&c| c != b' ' && c != b'\t');
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if c == b' ' || c == b'\t' {
                self.at += 1;
                continue;
            }
            if self.lang.line_comment.iter().any(|p| self.starts(p)) && !(flags & DOLLARS != 0 && c == b'#' && self.at > 0 && self.s[self.at - 1] == b'$') {
                self.take_rest(Kind::Comment);
                break;
            }
            if let Some((open, _)) = self.lang.block_comment
                && self.starts(open)
            {
                let start = self.at;
                self.at += open.len();
                let depth = self.block_body(start, 1);
                if depth > 0 {
                    return State { mode: BLOCK, data: depth };
                }
                continue;
            }
            if flags & PREPROCESSOR != 0 && c == b'#' && first_visible == Some(self.at) {
                // To the end of the line, or a comment.
                let start = self.at;
                while self.at < self.s.len() && !self.starts("//") && !self.starts("/*") {
                    self.at += 1;
                }
                self.emit(start, Kind::Macro);
                continue;
            }
            if flags & RUST != 0 && c == b'#' && (self.peek(1) == b'[' || self.peek(1) == b'!' && self.peek(2) == b'[') {
                let start = self.at;
                let mut depth = 0;
                while self.at < self.s.len() {
                    match self.s[self.at] {
                        b'[' => depth += 1,
                        b']' => {
                            depth -= 1;
                            if depth == 0 {
                                self.at += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.at += 1;
                }
                self.emit(start, Kind::Macro);
                continue;
            }
            if flags & DECORATORS != 0 && c == b'@' && is_ident_start(self.peek(1)) {
                let start = self.at;
                self.at += 1;
                while self.at < self.s.len() && (is_ident(self.s[self.at]) || self.s[self.at] == b'.') {
                    self.at += 1;
                }
                self.emit(start, Kind::Macro);
                continue;
            }
            if flags & DOLLARS != 0 && c == b'$' && (is_ident_start(self.peek(1)) || self.peek(1) == b'{') {
                let start = self.at;
                self.at += 1;
                if self.peek(0) == b'{' {
                    while self.at < self.s.len() && self.s[self.at] != b'}' {
                        self.at += 1;
                    }
                    self.at = (self.at + 1).min(self.s.len());
                } else {
                    while self.at < self.s.len() && (is_ident(self.s[self.at]) || self.s[self.at] == b':') {
                        self.at += 1;
                    }
                }
                self.emit(start, Kind::Constant);
                continue;
            }
            // Rust: 'a lifetimes, and characters.
            if flags & RUST != 0 && c == b'\'' {
                let start = self.at;
                let is_char = self.peek(1) == b'\\' || self.peek(2) == b'\'' || (self.peek(1) >= 0x80 && self.rest().iter().skip(1).take(5).any(|&b| b == b'\''));
                self.at += 1;
                if is_char {
                    if self.peek(0) == b'\\' {
                        self.at += 2;
                    }
                    while self.at < self.s.len() && self.s[self.at] != b'\'' {
                        self.at += 1;
                    }
                    self.at = (self.at + 1).min(self.s.len());
                    self.emit(start, Kind::String);
                } else {
                    while self.at < self.s.len() && is_ident(self.s[self.at]) {
                        self.at += 1;
                    }
                    self.emit(start, Kind::Keyword);
                }
                continue;
            }
            // Rust raw strings: r"...", r#"..."#, br"...".
            if flags & RUST != 0 && (c == b'r' || c == b'b' && self.peek(1) == b'r') && !self.at.checked_sub(1).is_some_and(|i| is_ident(self.s[i])) {
                let skip = if c == b'b' { 2 } else { 1 };
                let hashes = self.rest()[skip..].iter().take_while(|&&b| b == b'#').count();
                if self.peek(skip + hashes) == b'"' {
                    let start = self.at;
                    self.at += skip + hashes + 1;
                    let close: Vec<u8> = core::iter::once(b'"').chain(core::iter::repeat_n(b'#', hashes)).collect();
                    match self.rest().windows(close.len()).position(|w| w == close.as_slice()) {
                        Some(i) => {
                            self.at += i + close.len();
                            self.emit(start, Kind::String);
                        }
                        None => {
                            self.take_rest(Kind::String);
                            return State { mode: RAW, data: hashes as u8 };
                        }
                    }
                    continue;
                }
            }
            // String prefixes: b"", f"", r'' and the like.
            let prefix = if flags & (PREFIXES | RUST) != 0 && c.is_ascii_alphabetic() && !self.at.checked_sub(1).is_some_and(|i| is_ident(self.s[i])) {
                let letters = self.rest().iter().take_while(|b| b.is_ascii_alphabetic()).count();
                let ok = letters <= 2 && self.rest()[..letters].iter().all(|b| b"rbfuRBFU".contains(b)) && self.lang.quotes.contains(&self.peek(letters));
                if ok { letters } else { 0 }
            } else {
                0
            };
            let quote = self.peek(prefix);
            if self.lang.quotes.contains(&quote) && (prefix > 0 || c == quote) {
                let start = self.at;
                self.at += prefix;
                if flags & TRIPLE_QUOTES != 0 && self.peek(1) == quote && self.peek(2) == quote {
                    self.at += 3;
                    if !self.triple_body(start, quote) {
                        return State { mode: TRIPLE, data: quote };
                    }
                    continue;
                }
                self.at += 1;
                if !self.string_body(start, quote) {
                    let goes_on = flags & LONG_STRINGS != 0 || quote == b'`' && flags & TEMPLATES != 0 || self.s.ends_with(b"\\");
                    if goes_on {
                        return State { mode: STRING, data: quote };
                    }
                }
                continue;
            }
            if c.is_ascii_digit() || c == b'.' && self.peek(1).is_ascii_digit() && !self.at.checked_sub(1).is_some_and(|i| is_ident(self.s[i])) {
                self.number();
                continue;
            }
            if is_ident_start(c) || flags & TEMPLATES != 0 && c == b'$' {
                let start = self.word();
                let s = self.s;
                let word = &s[start..self.at];
                let word_len = word.len();
                let kind = if self.is_listed(self.lang.keywords, word) {
                    Kind::Keyword
                } else if self.is_listed(self.lang.constants, word) {
                    Kind::Constant
                } else if self.is_listed(self.lang.types, word) {
                    Kind::Type
                } else if flags & RUST != 0 && self.peek(0) == b'!' && self.peek(1) != b'=' {
                    self.at += 1;
                    Kind::Macro
                } else if self.next_visible() == b'(' {
                    Kind::Function
                } else if flags & CAPITAL_TYPES != 0 && word[0].is_ascii_uppercase() {
                    let all_caps = word_len > 1 && word.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
                    if all_caps { Kind::Constant } else { Kind::Type }
                } else {
                    Kind::Plain
                };
                self.emit(start, kind);
                continue;
            }
            // PowerShell's -eq, -and and friends.
            if flags & ANY_CASE != 0 && c == b'-' && self.peek(1).is_ascii_alphabetic() && self.at.checked_sub(1).is_some_and(|i| self.s[i] == b' ') {
                let start = self.at;
                self.at += 1;
                self.word();
                self.emit(start, Kind::Keyword);
                continue;
            }
            self.at += self.rest().iter().skip(1).take_while(|&&b| (b & 0xC0) == 0x80).count() + 1;
        }
        State::default()
    }

    fn markup(&mut self, state: State) -> State {
        let mut state = state;
        loop {
            match state.mode {
                MARKUP_COMMENT => {
                    if !self.until("-->", Kind::Comment) {
                        return state;
                    }
                }
                IN_TAG => {
                    if state.data != 0 {
                        let start = self.at;
                        if !self.string_body(start, state.data) {
                            return state;
                        }
                        state.data = 0;
                    }
                    // Attributes, values, and the tag's end.
                    loop {
                        if self.at >= self.s.len() {
                            return state;
                        }
                        let c = self.s[self.at];
                        if c == b'>' || c == b'/' && self.peek(1) == b'>' || c == b'?' && self.peek(1) == b'>' {
                            let start = self.at;
                            self.at += if c == b'>' { 1 } else { 2 };
                            self.emit(start, Kind::Tag);
                            break;
                        }
                        if c == b'"' || c == b'\'' {
                            let start = self.at;
                            self.at += 1;
                            if !self.string_body(start, c) {
                                return State { mode: IN_TAG, data: c };
                            }
                            continue;
                        }
                        if is_ident_start(c) {
                            let start = self.at;
                            while self.at < self.s.len() && (is_ident(self.s[self.at]) || matches!(self.s[self.at], b'-' | b':' | b'.')) {
                                self.at += 1;
                            }
                            self.emit(start, Kind::Attribute);
                            continue;
                        }
                        self.at += 1;
                    }
                }
                _ => {}
            }
            // Text between tags.
            loop {
                if self.at >= self.s.len() {
                    return State::default();
                }
                if self.starts("<!--") {
                    state = State { mode: MARKUP_COMMENT, data: 0 };
                    break;
                }
                let c = self.s[self.at];
                if c == b'<' && (is_ident_start(self.peek(1)) || matches!(self.peek(1), b'/' | b'!' | b'?')) {
                    let start = self.at;
                    self.at += 1;
                    if matches!(self.peek(0), b'/' | b'!' | b'?') {
                        self.at += 1;
                    }
                    while self.at < self.s.len() && (is_ident(self.s[self.at]) || matches!(self.s[self.at], b'-' | b':' | b'.')) {
                        self.at += 1;
                    }
                    self.emit(start, Kind::Tag);
                    state = State { mode: IN_TAG, data: 0 };
                    break;
                }
                if c == b'&' {
                    let start = self.at;
                    let end = self.rest().iter().take(12).position(|&b| b == b';');
                    if let Some(end) = end {
                        self.at += end + 1;
                        self.emit(start, Kind::Constant);
                        continue;
                    }
                }
                self.at += 1;
            }
        }
    }

    fn css(&mut self, state: State) -> State {
        let mut depth = state.data;
        if state.mode == BLOCK && self.block_body(0, 1) > 0 {
            return state;
        }
        // Properties come first in a declaration, values after a colon.
        let mut in_value = false;
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if self.starts("/*") {
                let start = self.at;
                self.at += 2;
                if self.block_body(start, 1) > 0 {
                    return State { mode: BLOCK, data: depth };
                }
                continue;
            }
            match c {
                b'{' => {
                    depth = depth.saturating_add(1);
                    in_value = false;
                    self.at += 1;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    in_value = false;
                    self.at += 1;
                }
                b';' => {
                    in_value = false;
                    self.at += 1;
                }
                b':' if depth > 0 && !in_value => {
                    in_value = true;
                    self.at += 1;
                }
                b'"' | b'\'' => {
                    let start = self.at;
                    self.at += 1;
                    self.string_body(start, c);
                }
                b'@' => {
                    let start = self.at;
                    self.at += 1;
                    self.word_with_dashes();
                    self.emit(start, Kind::Keyword);
                }
                b'#' if depth > 0 && in_value => {
                    let start = self.at;
                    self.at += 1;
                    self.word_with_dashes();
                    self.emit(start, Kind::Number);
                }
                b'#' | b'.' if !(depth > 0 && in_value) && is_ident_start(self.peek(1)) || c == b'.' && self.peek(1) == b'-' => {
                    let start = self.at;
                    self.at += 1;
                    self.word_with_dashes();
                    self.emit(start, Kind::Type);
                }
                b'!' if self.rest()[1..].starts_with(b"important") => {
                    let start = self.at;
                    self.at += 10;
                    self.emit(start, Kind::Keyword);
                }
                _ if c.is_ascii_digit() || (c == b'.' || c == b'-') && self.peek(1).is_ascii_digit() => {
                    let start = self.at;
                    self.at += 1;
                    while self.at < self.s.len() && (self.s[self.at].is_ascii_alphanumeric() || matches!(self.s[self.at], b'.' | b'%')) {
                        self.at += 1;
                    }
                    self.emit(start, Kind::Number);
                }
                _ if is_ident_start(c) || c == b'-' && (is_ident_start(self.peek(1)) || self.peek(1) == b'-') => {
                    let start = self.at;
                    self.word_with_dashes();
                    let kind = if self.peek(0) == b'(' {
                        Kind::Function
                    } else if depth > 0 && !in_value {
                        Kind::Attribute
                    } else if depth > 0 {
                        Kind::Plain
                    } else {
                        Kind::Tag
                    };
                    self.emit(start, kind);
                }
                b':' => {
                    // A pseudo-class in a selector.
                    let start = self.at;
                    self.at += 1;
                    if self.peek(0) == b':' {
                        self.at += 1;
                    }
                    self.word_with_dashes();
                    self.emit(start, Kind::Keyword);
                }
                _ => self.at += 1,
            }
        }
        if depth > 0 { State { mode: DECLARATIONS, data: depth } } else { State::default() }
    }

    fn word_with_dashes(&mut self) {
        while self.at < self.s.len() && (is_ident(self.s[self.at]) || self.s[self.at] == b'-') {
            self.at += 1;
        }
    }

    fn markdown(&mut self, state: State) -> State {
        let trimmed = self.s.iter().position(|&c| c != b' ').unwrap_or(self.s.len());
        let fence = self.s[trimmed..].starts_with(b"```") || self.s[trimmed..].starts_with(b"~~~");
        if state.mode == FENCE {
            self.take_rest(if fence { Kind::Macro } else { Kind::String });
            return if fence { State::default() } else { state };
        }
        if state.mode == MARKUP_COMMENT && !self.until("-->", Kind::Comment) {
            return state;
        }
        if fence {
            self.take_rest(Kind::Macro);
            return State { mode: FENCE, data: 0 };
        }
        let rest = &self.s[trimmed..];
        if rest.starts_with(b"#") && trimmed < 4 {
            self.take_rest(Kind::Heading);
            return State::default();
        }
        if rest.starts_with(b">") {
            self.take_rest(Kind::Comment);
            return State::default();
        }
        // A list's marker.
        let marker = match rest {
            [b'-' | b'*' | b'+', b' ', ..] => 1,
            _ => rest.iter().take_while(|b| b.is_ascii_digit()).count().checked_add(1).filter(|&n| n > 1 && matches!(rest.get(n - 1), Some(b'.' | b')'))).unwrap_or(0),
        };
        if marker > 0 {
            self.at = trimmed;
            let start = self.at;
            self.at += marker;
            self.emit(start, Kind::Keyword);
        }
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if c == b'`' {
                let start = self.at;
                self.at += 1;
                match self.rest().iter().position(|&b| b == b'`') {
                    Some(i) => self.at += i + 1,
                    None => self.at = self.s.len(),
                }
                self.emit(start, Kind::String);
                continue;
            }
            if self.starts("<!--") {
                if !self.until("-->", Kind::Comment) {
                    return State { mode: MARKUP_COMMENT, data: 0 };
                }
                continue;
            }
            if c == b'[' {
                // [text](link): the link coloured.
                if let Some(close) = self.rest().iter().position(|&b| b == b']')
                    && self.peek(close + 1) == b'('
                    && let Some(end) = self.rest()[close..].iter().position(|&b| b == b')')
                {
                    let text_start = self.at;
                    self.at += close + 1;
                    self.emit(text_start, Kind::Function);
                    let start = self.at;
                    self.at = text_start + close + end + 1;
                    self.emit(start, Kind::String);
                    continue;
                }
            }
            if (c == b'*' || c == b'_') && self.peek(1) == c {
                // **strong**
                let start = self.at;
                let close = [c, c];
                if let Some(i) = self.rest()[2..].windows(2).position(|w| w == close) {
                    self.at += i + 4;
                    self.emit(start, Kind::Keyword);
                    continue;
                }
            }
            self.at += 1;
        }
        State::default()
    }

    /// JSON, TOML, INI and YAML: keys, sections, strings, numbers.
    fn config(&mut self, state: State) -> State {
        let family = self.lang.family;
        if state.mode == TRIPLE && !self.triple_body(0, state.data) {
            return state;
        }
        let first = self.s.iter().position(|&c| c != b' ' && c != b'\t').unwrap_or(self.s.len());
        self.at = first;
        if matches!(family, Family::Toml | Family::Ini) && self.peek(0) == b'[' {
            let start = self.at;
            match self.rest().iter().rposition(|&b| b == b']') {
                Some(i) => self.at += i + 1,
                None => self.at = self.s.len(),
            }
            self.emit(start, Kind::Heading);
        }
        if family == Family::Yaml && (self.starts("---") || self.starts("...")) && self.s.len() == first + 3 {
            self.take_rest(Kind::Keyword);
        }
        if family == Family::Yaml && self.peek(0) == b'-' && matches!(self.peek(1), b' ' | 0) {
            let start = self.at;
            self.at += 1;
            self.emit(start, Kind::Keyword);
            while self.peek(0) == b' ' {
                self.at += 1;
            }
        }
        // A key: up to = (TOML, INI) or : (YAML).
        let separator = match family {
            Family::Toml | Family::Ini => b'=',
            Family::Yaml => b':',
            _ => 0,
        };
        if separator != 0 && self.at < self.s.len() && !self.lang.line_comment.iter().any(|p| self.starts(p)) {
            let rest = self.rest();
            let mut quote = 0u8;
            let key_end = rest.iter().enumerate().position(|(i, &b)| {
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                    return false;
                }
                if b == b'"' || b == b'\'' {
                    quote = b;
                    return false;
                }
                b == separator && (separator == b'=' || matches!(rest.get(i + 1), None | Some(b' ' | b'\t')))
            });
            if let Some(end) = key_end
                && end > 0
                && !rest[..end].contains(&b'#')
            {
                let start = self.at;
                let trimmed = rest[..end].iter().rposition(|&b| b != b' ' && b != b'\t').map_or(0, |p| p + 1);
                self.at += trimmed;
                self.emit(start, Kind::Attribute);
                self.at = start + end + 1;
            }
        }
        while self.at < self.s.len() {
            let c = self.s[self.at];
            if self.lang.line_comment.iter().any(|p| self.starts(p)) && (self.at == 0 || matches!(self.s[self.at - 1], b' ' | b'\t')) {
                self.take_rest(Kind::Comment);
                break;
            }
            if self.lang.quotes.contains(&c) {
                let start = self.at;
                if family == Family::Toml && self.peek(1) == c && self.peek(2) == c {
                    self.at += 3;
                    if !self.triple_body(start, c) {
                        return State { mode: TRIPLE, data: c };
                    }
                    continue;
                }
                self.at += 1;
                self.string_body(start, c);
                // A JSON key is a string followed by a colon.
                if family == Family::Json && self.next_visible() == b':'
                    && let Some(last) = self.out.last_mut()
                {
                    last.2 = Kind::Attribute;
                }
                continue;
            }
            if c.is_ascii_digit() || c == b'-' && self.peek(1).is_ascii_digit() && family != Family::Ini {
                let start = self.at;
                self.at += 1;
                while self.at < self.s.len() && (self.s[self.at].is_ascii_alphanumeric() || matches!(self.s[self.at], b'.' | b'_' | b'-' | b':' | b'+')) {
                    self.at += 1;
                }
                self.emit(start, Kind::Number);
                continue;
            }
            if is_ident_start(c) || c == b'~' {
                let start = self.at;
                while self.at < self.s.len() && (is_ident(self.s[self.at]) || self.s[self.at] == b'~') {
                    self.at += 1;
                }
                let word = &self.s[start..self.at];
                if self.lang.constants.iter().any(|k| k.as_bytes().eq_ignore_ascii_case(word)) && !(self.at < self.s.len() && is_ident(self.s[self.at])) {
                    self.emit(start, Kind::Constant);
                }
                continue;
            }
            if family == Family::Yaml && (c == b'&' || c == b'*') && is_ident_start(self.peek(1)) {
                let start = self.at;
                self.at += 1;
                self.word();
                self.emit(start, Kind::Macro);
                continue;
            }
            self.at += 1;
        }
        State::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn kinds<'t>(lang: &Lang, text: &'t str, state: State) -> (Vec<(&'t str, Kind)>, State) {
        let mut spans = Vec::new();
        let next = line(lang, text, state, &mut spans);
        (spans.iter().map(|&(a, b, k)| (&text[a..b], k)).collect(), next)
    }

    #[test]
    fn rust() {
        let (spans, next) = kinds(&RUST_LANG, "pub fn main() -> Option<u8> { println!(\"hi {}\", 'x'); } // done", State::default());
        assert_eq!(
            spans,
            vec![
                ("pub", Kind::Keyword),
                ("fn", Kind::Keyword),
                ("main", Kind::Function),
                ("Option", Kind::Type),
                ("u8", Kind::Type),
                ("println!", Kind::Macro),
                ("\"hi {}\"", Kind::String),
                ("'x'", Kind::String),
                ("// done", Kind::Comment)
            ]
        );
        assert_eq!(next, State::default());
        let (spans, next) = kinds(&RUST_LANG, "let s = r#\"raw /* \"# ; /* a /* nested */", State::default());
        assert_eq!(spans[1], ("r#\"raw /* \"#", Kind::String));
        assert_eq!(next, State { mode: BLOCK, data: 1 });
        let (spans, next) = kinds(&RUST_LANG, "still */ fn f<'a>(x: &'a str) {}", next);
        assert_eq!(spans[0], ("still */", Kind::Comment));
        assert!(spans.contains(&("'a", Kind::Keyword)));
        assert_eq!(next, State::default());
    }

    #[test]
    fn python_and_c() {
        let (spans, next) = kinds(&PYTHON_LANG, "@cache\ndef f(x=0x1F, y=1e-3): return f\"{x}\" + '''doc", State::default());
        assert_eq!(spans[0], ("@cache", Kind::Macro));
        assert!(spans.contains(&("0x1F", Kind::Number)));
        assert!(spans.contains(&("1e-3", Kind::Number)));
        assert!(spans.contains(&("f\"{x}\"", Kind::String)));
        assert_eq!(next, State { mode: TRIPLE, data: b'\'' });
        let (spans, _) = kinds(&C_LANG, "  #include <stdio.h> // io", State::default());
        assert_eq!(spans, vec![("#include <stdio.h> ", Kind::Macro), ("// io", Kind::Comment)]);
    }

    #[test]
    fn markup_and_config() {
        let (spans, next) = kinds(&HTML_LANG, "<a href=\"x\">link</a><!-- note", State::default());
        assert_eq!(spans[0], ("<a", Kind::Tag));
        assert_eq!(spans[1], ("href", Kind::Attribute));
        assert_eq!(spans[2], ("\"x\"", Kind::String));
        assert_eq!(next, State { mode: MARKUP_COMMENT, data: 0 });
        let (spans, _) = kinds(&JSON_LANG, "{\"name\": \"genesis\", \"n\": 3, \"ok\": true}", State::default());
        assert_eq!(spans[0], ("\"name\"", Kind::Attribute));
        assert_eq!(spans[1], ("\"genesis\"", Kind::String));
        assert!(spans.contains(&("3", Kind::Number)));
        assert!(spans.contains(&("true", Kind::Constant)));
        let (spans, _) = kinds(&TOML_LANG, "[package]", State::default());
        assert_eq!(spans, vec![("[package]", Kind::Heading)]);
        let (spans, _) = kinds(&TOML_LANG, "edition = \"2024\" # year", State::default());
        assert_eq!(spans, vec![("edition", Kind::Attribute), ("\"2024\"", Kind::String), ("# year", Kind::Comment)]);
        let (spans, _) = kinds(&YAML_LANG, "- name: Build # step", State::default());
        assert_eq!(spans, vec![("-", Kind::Keyword), ("name", Kind::Attribute), ("# step", Kind::Comment)]);
        let (spans, next) = kinds(&CSS_LANG, "a.link:hover { color: #fff; margin: 0 4px !important }", State::default());
        assert!(spans.contains(&("a", Kind::Tag)));
        assert!(spans.contains(&(".link", Kind::Type)));
        assert!(spans.contains(&(":hover", Kind::Keyword)));
        assert!(spans.contains(&("color", Kind::Attribute)));
        assert!(spans.contains(&("#fff", Kind::Number)));
        assert!(spans.contains(&("4px", Kind::Number)));
        assert_eq!(next, State::default());
    }
}
