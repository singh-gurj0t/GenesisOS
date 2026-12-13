//! Reading a script's tokens into statements and expressions: operator
//! precedence, automatic semicolons, functions and arrow functions,
//! classes, destructuring, template literals and spread.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::lexer::{self, Lexed, Token};

/// How deeply statements and expressions may nest (each level uses the
/// stack, which is small in Genesis's programs).
const MAX_DEPTH: usize = 100;

const RESERVED: [&str; 37] = [
    "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "export", "extends", "false",
    "finally", "for", "function", "if", "import", "in", "instanceof", "new", "null", "return", "super", "switch", "this", "throw", "true",
    "try", "typeof", "var", "void", "while", "with", "yield", "enum",
];

/// A whole script: its statements, and the names `var` declares at its top.
pub struct Program {
    pub body: Vec<Stmt>,
    pub vars: Vec<Name>,
}

pub fn parse(source: &str) -> Result<Program, String> {
    let mut parser = Parser::new(source)?;
    parser.vars.push(Vec::new());
    let mut body = Vec::new();
    while parser.peek() != &Token::End {
        body.push(parser.statement()?);
    }
    Ok(Program { body, vars: parser.vars.pop().unwrap_or_default() })
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Lexed>,
    at: usize,
    depth: usize,
    /// For each function being read, the names its `var`s declare.
    vars: Vec<Vec<Name>>,
    /// Reading a `for (...)`'s start: `in` ends it rather than being an
    /// operator.
    no_in: bool,
}

type Parsed<T> = Result<T, String>;

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Parsed<Parser<'a>> {
        Ok(Parser { source, tokens: lexer::tokenize(source)?, at: 0, depth: 0, vars: Vec::new(), no_in: false })
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.at].token
    }

    fn peek_at(&self, ahead: usize) -> &Token {
        &self.tokens[(self.at + ahead).min(self.tokens.len() - 1)].token
    }

    fn next(&mut self) -> Token {
        let token = self.tokens[self.at].token.clone();
        if self.at < self.tokens.len() - 1 {
            self.at += 1;
        }
        token
    }

    fn is(&self, punct: &str) -> bool {
        matches!(self.peek(), Token::Punct(p) if *p == punct)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Token::Name(n) if n == word)
    }

    fn eat(&mut self, punct: &str) -> bool {
        let found = self.is(punct);
        if found {
            self.next();
        }
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        if found {
            self.next();
        }
        found
    }

    fn error<T>(&self, what: &str) -> Parsed<T> {
        let at = self.tokens[self.at].at;
        let line = self.source[..at.min(self.source.len())].matches('\n').count() + 1;
        let found = match self.peek() {
            Token::End => String::from("the end"),
            Token::Name(n) => format!("'{n}'"),
            Token::Punct(p) => format!("'{p}'"),
            Token::Number(_) => String::from("a number"),
            Token::String(_) | Token::Template(..) => String::from("a string"),
            Token::Regex(..) => String::from("a regular expression"),
        };
        Err(format!("line {line}: {what}, but found {found}"))
    }

    fn expect(&mut self, punct: &str) -> Parsed<()> {
        if self.eat(punct) { Ok(()) } else { self.error(&format!("expected '{punct}'")) }
    }

    /// A semicolon, or a place one can be left out: before `}`, at the
    /// end, or at a line break.
    fn semicolon(&mut self) -> Parsed<()> {
        if self.eat(";") || self.is("}") || self.peek() == &Token::End || self.tokens[self.at].newline {
            return Ok(());
        }
        self.error("expected ';'")
    }

    fn deeper(&mut self) -> Parsed<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.error("the script nests too deeply");
        }
        Ok(())
    }

    fn name(&mut self) -> Parsed<Name> {
        match self.peek().clone() {
            Token::Name(n) if !RESERVED.contains(&n.as_str()) => {
                self.next();
                Ok(Rc::from(n))
            }
            _ => self.error("expected a name"),
        }
    }

    /// A property name: any word (reserved ones too), string or number.
    fn property_name(&mut self) -> Parsed<Key> {
        match self.next() {
            Token::Name(n) | Token::String(n) => Ok(Key::Static(Rc::from(n))),
            Token::Number(n) => Ok(Key::Static(Rc::from(crate::number::to_string(n)))),
            Token::Punct("[") => {
                let key = self.assignment()?;
                self.expect("]")?;
                Ok(Key::Computed(key))
            }
            _ => {
                self.at -= 1;
                self.error("expected a property name")
            }
        }
    }

    fn declare_var(&mut self, pattern: &Pattern) {
        let mut names = Vec::new();
        bound_names(pattern, &mut names);
        if let Some(vars) = self.vars.last_mut() {
            for name in names {
                if !vars.contains(&name) {
                    vars.push(name);
                }
            }
        }
    }

    // Statements.

    fn statement(&mut self) -> Parsed<Stmt> {
        self.deeper()?;
        let statement = self.statement_inner();
        self.depth -= 1;
        statement
    }

    fn statement_inner(&mut self) -> Parsed<Stmt> {
        let word = match self.peek() {
            Token::Name(n) => n.clone(),
            Token::Punct("{") => return Ok(Stmt::Block(self.block()?)),
            Token::Punct(";") => {
                self.next();
                return Ok(Stmt::Empty);
            }
            _ => return self.expression_statement(),
        };
        // A label: `name:`.
        if self.peek_at(1) == &Token::Punct(":") && !RESERVED.contains(&word.as_str()) {
            self.next();
            self.next();
            return Ok(Stmt::Labeled(Rc::from(word), Box::new(self.statement()?)));
        }
        match word.as_str() {
            "var" | "const" => {
                let declaration = self.declaration()?;
                self.semicolon()?;
                Ok(declaration)
            }
            "let" if matches!(self.peek_at(1), Token::Name(_) | Token::Punct("[") | Token::Punct("{")) => {
                let declaration = self.declaration()?;
                self.semicolon()?;
                Ok(declaration)
            }
            "function" => {
                self.next();
                if self.is("*") {
                    return self.error("generator functions aren't supported yet");
                }
                let name = self.name()?;
                Ok(Stmt::Function(self.function(Some(name), false, false)?))
            }
            "async" if self.peek_at(1) == &Token::Name(String::from("function")) && !self.tokens[self.at + 1].newline => {
                self.next();
                self.next();
                if self.is("*") {
                    return self.error("async generator functions aren't supported yet");
                }
                let name = self.name()?;
                Ok(Stmt::Function(self.function(Some(name), false, true)?))
            }
            "class" => {
                self.next();
                let name = self.name()?;
                Ok(Stmt::Class(self.class(Some(name))?))
            }
            "if" => {
                self.next();
                self.expect("(")?;
                let test = self.expression()?;
                self.expect(")")?;
                let yes = Box::new(self.statement()?);
                let no = if self.eat_word("else") { Some(Box::new(self.statement()?)) } else { None };
                Ok(Stmt::If(test, yes, no))
            }
            "while" => {
                self.next();
                self.expect("(")?;
                let test = self.expression()?;
                self.expect(")")?;
                Ok(Stmt::While(test, Box::new(self.statement()?)))
            }
            "do" => {
                self.next();
                let body = Box::new(self.statement()?);
                if !self.eat_word("while") {
                    return self.error("expected 'while'");
                }
                self.expect("(")?;
                let test = self.expression()?;
                self.expect(")")?;
                self.eat(";");
                Ok(Stmt::DoWhile(body, test))
            }
            "for" => self.for_statement(),
            "return" => {
                self.next();
                let value = if self.is(";") || self.is("}") || self.peek() == &Token::End || self.tokens[self.at].newline { None } else { Some(self.expression()?) };
                self.semicolon()?;
                Ok(Stmt::Return(value))
            }
            "break" | "continue" => {
                self.next();
                let label = match self.peek() {
                    Token::Name(n) if !self.tokens[self.at].newline && !RESERVED.contains(&n.as_str()) => Some(self.name()?),
                    _ => None,
                };
                self.semicolon()?;
                Ok(if word == "break" { Stmt::Break(label) } else { Stmt::Continue(label) })
            }
            "throw" => {
                self.next();
                let value = self.expression()?;
                self.semicolon()?;
                Ok(Stmt::Throw(value))
            }
            "try" => {
                self.next();
                let block = self.block()?;
                let handler = if self.eat_word("catch") {
                    let parameter = if self.eat("(") {
                        let pattern = self.binding()?;
                        self.expect(")")?;
                        Some(pattern)
                    } else {
                        None
                    };
                    Some((parameter, self.block()?))
                } else {
                    None
                };
                let finalizer = if self.eat_word("finally") { Some(self.block()?) } else { None };
                if handler.is_none() && finalizer.is_none() {
                    return self.error("expected 'catch' or 'finally'");
                }
                Ok(Stmt::Try(block, handler, finalizer))
            }
            "switch" => {
                self.next();
                self.expect("(")?;
                let value = self.expression()?;
                self.expect(")")?;
                self.expect("{")?;
                let mut cases = Vec::new();
                while !self.eat("}") {
                    let test = if self.eat_word("case") {
                        Some(self.expression()?)
                    } else if self.eat_word("default") {
                        None
                    } else {
                        return self.error("expected 'case' or 'default'");
                    };
                    self.expect(":")?;
                    let mut body = Vec::new();
                    while !self.is_word("case") && !self.is_word("default") && !self.is("}") {
                        body.push(self.statement()?);
                    }
                    cases.push((test, body));
                }
                Ok(Stmt::Switch(value, cases))
            }
            "import" | "export" => self.error("modules (import and export) aren't supported yet"),
            "debugger" => {
                self.next();
                self.semicolon()?;
                Ok(Stmt::Empty)
            }
            _ => self.expression_statement(),
        }
    }

    fn expression_statement(&mut self) -> Parsed<Stmt> {
        let expression = self.expression()?;
        self.semicolon()?;
        Ok(Stmt::Expr(expression))
    }

    fn block(&mut self) -> Parsed<Vec<Stmt>> {
        self.expect("{")?;
        let mut body = Vec::new();
        while !self.eat("}") {
            if self.peek() == &Token::End {
                return self.error("expected '}'");
            }
            body.push(self.statement()?);
        }
        Ok(body)
    }

    fn var_kind(&mut self) -> Option<VarKind> {
        let kind = match self.peek() {
            Token::Name(n) if n == "var" => VarKind::Var,
            Token::Name(n) if n == "let" => VarKind::Let,
            Token::Name(n) if n == "const" => VarKind::Const,
            _ => return None,
        };
        self.next();
        Some(kind)
    }

    fn declaration(&mut self) -> Parsed<Stmt> {
        let kind = self.var_kind().unwrap_or(VarKind::Var);
        let mut declarations = Vec::new();
        loop {
            let pattern = self.binding()?;
            let value = if self.eat("=") { Some(self.assignment()?) } else { None };
            if kind == VarKind::Var {
                self.declare_var(&pattern);
            }
            declarations.push((pattern, value));
            if !self.eat(",") {
                break;
            }
        }
        Ok(Stmt::Var(kind, declarations))
    }

    fn for_statement(&mut self) -> Parsed<Stmt> {
        self.next();
        if self.is_word("await") {
            return self.error("for await isn't supported yet");
        }
        self.expect("(")?;
        let mut init = None;
        if !self.is(";") {
            let saved = self.no_in;
            self.no_in = true;
            let start = self.at;
            if let Some(kind) = self.var_kind() {
                let pattern = self.binding()?;
                if self.is_word("of") || self.is_word("in") {
                    self.no_in = saved;
                    let of = self.next() == Token::Name(String::from("of"));
                    if kind == VarKind::Var {
                        self.declare_var(&pattern);
                    }
                    return self.for_in_rest(Some(kind), pattern, of);
                }
                self.at = start;
                init = Some(Box::new(self.declaration()?));
            } else {
                let expression = self.expression()?;
                if self.is_word("of") || self.is_word("in") {
                    self.no_in = saved;
                    let of = self.next() == Token::Name(String::from("of"));
                    let pattern = self.to_pattern(expression)?;
                    return self.for_in_rest(None, pattern, of);
                }
                init = Some(Box::new(Stmt::Expr(expression)));
            }
            self.no_in = saved;
        }
        self.expect(";")?;
        let test = if self.is(";") { None } else { Some(self.expression()?) };
        self.expect(";")?;
        let update = if self.is(")") { None } else { Some(self.expression()?) };
        self.expect(")")?;
        Ok(Stmt::For(init, test, update, Box::new(self.statement()?)))
    }

    fn for_in_rest(&mut self, declare: Option<VarKind>, target: Pattern, of: bool) -> Parsed<Stmt> {
        let object = if of { self.assignment()? } else { self.expression()? };
        self.expect(")")?;
        Ok(Stmt::ForIn { declare, target, object, body: Box::new(self.statement()?), of })
    }

    /// A name or destructuring pattern, where variables are declared.
    fn binding(&mut self) -> Parsed<Pattern> {
        if self.eat("[") {
            let mut items = Vec::new();
            let mut rest = None;
            while !self.eat("]") {
                if self.eat(",") {
                    items.push(None);
                    continue;
                }
                if self.eat("...") {
                    rest = Some(Box::new(self.binding()?));
                    self.eat(",");
                    continue;
                }
                let pattern = self.binding()?;
                let default = if self.eat("=") { Some(self.assignment()?) } else { None };
                items.push(Some((pattern, default)));
                if !self.is("]") {
                    self.expect(",")?;
                }
            }
            return Ok(Pattern::Array(items, rest));
        }
        if self.eat("{") {
            let mut props = Vec::new();
            let mut rest = None;
            while !self.eat("}") {
                if self.eat("...") {
                    rest = Some(Box::new(self.binding()?));
                } else {
                    let key = self.property_name()?;
                    let pattern = if self.eat(":") {
                        self.binding()?
                    } else {
                        match &key {
                            Key::Static(name) => Pattern::Name(name.clone()),
                            Key::Computed(_) => return self.error("expected ':'"),
                        }
                    };
                    let default = if self.eat("=") { Some(self.assignment()?) } else { None };
                    props.push((key, pattern, default));
                }
                if !self.is("}") {
                    self.expect(",")?;
                }
            }
            return Ok(Pattern::Object(props, rest));
        }
        Ok(Pattern::Name(self.name()?))
    }

    // Functions and classes.

    /// A function's parameters and body, from its "(".
    fn function(&mut self, name: Option<Name>, arrow: bool, is_async: bool) -> Parsed<Rc<Function>> {
        self.vars.push(Vec::new());
        let result = self.function_inner(name, arrow);
        let vars = self.vars.pop().unwrap_or_default();
        result.map(|mut function| {
            function.vars = vars;
            function.is_async = is_async;
            Rc::new(function)
        })
    }

    fn function_inner(&mut self, name: Option<Name>, arrow: bool) -> Parsed<Function> {
        let saved = core::mem::replace(&mut self.no_in, false);
        self.expect("(")?;
        let (mut params, mut rest) = (Vec::new(), None);
        while !self.eat(")") {
            if self.eat("...") {
                rest = Some(self.binding()?);
                self.eat(",");
                continue;
            }
            let pattern = self.binding()?;
            let default = if self.eat("=") { Some(self.assignment()?) } else { None };
            params.push((pattern, default));
            if !self.is(")") {
                self.expect(",")?;
            }
        }
        let body = if arrow {
            self.expect("=>")?;
            if self.is("{") {
                self.block()?
            } else {
                vec![Stmt::Return(Some(self.assignment()?))]
            }
        } else {
            self.block()?
        };
        self.no_in = saved;
        Ok(Function { name, params, rest, body, arrow, is_async: false, vars: Vec::new() })
    }

    fn class(&mut self, name: Option<Name>) -> Parsed<Rc<Class>> {
        let extends = if self.eat_word("extends") { Some(self.call_member(false)?) } else { None };
        self.expect("{")?;
        let mut class = Class { name, extends, constructor: None, members: Vec::new(), fields: Vec::new() };
        while !self.eat("}") {
            if self.eat(";") {
                continue;
            }
            let is_static = self.is_word("static") && !matches!(self.peek_at(1), Token::Punct("(") | Token::Punct("="));
            if is_static {
                self.next();
            }
            let mut kind = MethodKind::Method;
            if (self.is_word("get") || self.is_word("set")) && !matches!(self.peek_at(1), Token::Punct("(") | Token::Punct("=") | Token::Punct(";") | Token::Punct("}")) {
                kind = if self.next() == Token::Name(String::from("get")) { MethodKind::Getter } else { MethodKind::Setter };
            }
            let is_async = self.is_word("async") && !matches!(self.peek_at(1), Token::Punct("(" | "=" | ";" | "}")) && !self.tokens[self.at + 1].newline;
            if is_async {
                self.next();
            }
            if self.is("*") {
                return self.error("generator methods aren't supported yet");
            }
            if self.is("#") {
                return self.error("private (#) members aren't supported yet");
            }
            let key = self.property_name()?;
            if self.is("(") {
                let method_name = if let Key::Static(n) = &key { Some(n.clone()) } else { None };
                let function = self.function(method_name, false, is_async)?;
                match &key {
                    Key::Static(n) if &**n == "constructor" && !is_static => class.constructor = Some(function),
                    _ => class.members.push((is_static, key, kind, function)),
                }
            } else {
                let value = if self.eat("=") { Some(self.assignment()?) } else { None };
                self.semicolon()?;
                class.fields.push((is_static, key, value));
            }
        }
        Ok(Rc::new(class))
    }

    // Expressions.

    fn expression(&mut self) -> Parsed<Expr> {
        let first = self.assignment()?;
        if !self.is(",") {
            return Ok(first);
        }
        let mut all = vec![first];
        while self.eat(",") {
            all.push(self.assignment()?);
        }
        Ok(Expr::Sequence(all))
    }

    /// Whether an arrow function starts here: `x =>` or `(...) =>`.
    fn arrow_ahead(&self, offset: usize) -> bool {
        match self.peek_at(offset) {
            Token::Name(n) if !RESERVED.contains(&n.as_str()) => self.peek_at(offset + 1) == &Token::Punct("=>"),
            Token::Punct("(") => {
                let mut depth = 0;
                let mut at = self.at + offset;
                while at < self.tokens.len() {
                    match &self.tokens[at].token {
                        Token::Punct("(" | "[" | "{") => depth += 1,
                        Token::Punct(")" | "]" | "}") => {
                            depth -= 1;
                            if depth == 0 {
                                return self.tokens.get(at + 1).is_some_and(|t| t.token == Token::Punct("=>"));
                            }
                        }
                        Token::End => return false,
                        _ => {}
                    }
                    at += 1;
                }
                false
            }
            _ => false,
        }
    }

    fn assignment(&mut self) -> Parsed<Expr> {
        self.deeper()?;
        let result = self.assignment_inner();
        self.depth -= 1;
        result
    }

    fn assignment_inner(&mut self) -> Parsed<Expr> {
        // `async x => ...` and `async (...) => ...`, then plain arrows.
        let is_async = self.is_word("async") && !self.tokens[(self.at + 1).min(self.tokens.len() - 1)].newline && self.arrow_ahead(1);
        if is_async {
            self.next();
        }
        if is_async || self.arrow_ahead(0) {
            if let Token::Name(n) = self.peek().clone() {
                self.next();
                self.next();
                self.vars.push(Vec::new());
                let body = if self.is("{") { self.block() } else { self.assignment().map(|e| vec![Stmt::Return(Some(e))]) };
                let vars = self.vars.pop().unwrap_or_default();
                let params = vec![(Pattern::Name(Rc::from(n)), None)];
                return Ok(Expr::Function(Rc::new(Function { name: None, params, rest: None, body: body?, arrow: true, is_async, vars })));
            }
            return Ok(Expr::Function(self.function(None, true, is_async)?));
        }
        let left = self.conditional()?;
        const ASSIGNMENTS: [&str; 16] = ["=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??="];
        if let Token::Punct(op) = *self.peek()
            && ASSIGNMENTS.contains(&op)
        {
            self.next();
            let target = if op == "=" {
                self.to_pattern(left)?
            } else {
                match left {
                    Expr::Ident(name) => Pattern::Name(name),
                    member @ Expr::Member(..) => Pattern::Member(member),
                    _ => return self.error("that can't be assigned to"),
                }
            };
            let value = self.assignment()?;
            return Ok(Expr::Assign(op, Box::new(target), Box::new(value)));
        }
        Ok(left)
    }

    /// What an expression stands for when assigned to.
    fn to_pattern(&self, expression: Expr) -> Parsed<Pattern> {
        let with_default = |this: &Self, item: Expr| -> Parsed<(Pattern, Option<Expr>)> {
            match item {
                Expr::Assign("=", target, default) => Ok((*target, Some(*default))),
                other => Ok((this.to_pattern(other)?, None)),
            }
        };
        match expression {
            Expr::Ident(name) => Ok(Pattern::Name(name)),
            member @ Expr::Member(..) => Ok(Pattern::Member(member)),
            Expr::Array(items) => {
                let mut patterns = Vec::new();
                let mut rest = None;
                for item in items {
                    match item {
                        Item::Hole => patterns.push(None),
                        Item::Spread(e) => rest = Some(Box::new(self.to_pattern(e)?)),
                        Item::Expr(e) => patterns.push(Some(with_default(self, e)?)),
                    }
                }
                Ok(Pattern::Array(patterns, rest))
            }
            Expr::Object(props) => {
                let mut patterns = Vec::new();
                let mut rest = None;
                for prop in props {
                    match prop {
                        Prop::Value(key, value) => {
                            let (pattern, default) = with_default(self, value)?;
                            patterns.push((key, pattern, default));
                        }
                        Prop::Spread(e) => rest = Some(Box::new(self.to_pattern(e)?)),
                        _ => return self.error("that can't be assigned to"),
                    }
                }
                Ok(Pattern::Object(patterns, rest))
            }
            _ => self.error("that can't be assigned to"),
        }
    }

    fn conditional(&mut self) -> Parsed<Expr> {
        let test = self.binary(0)?;
        if !self.eat("?") {
            return Ok(test);
        }
        let saved = core::mem::replace(&mut self.no_in, false);
        let yes = self.assignment()?;
        self.no_in = saved;
        self.expect(":")?;
        let no = self.assignment()?;
        Ok(Expr::Conditional(Box::new(test), Box::new(yes), Box::new(no)))
    }

    /// The binary operator here, and how tightly it binds.
    fn binary_op(&self) -> Option<(&'static str, u8)> {
        let op: &'static str = match self.peek() {
            Token::Punct(p) => *p,
            Token::Name(n) if n == "instanceof" => "instanceof",
            Token::Name(n) if n == "in" && !self.no_in => "in",
            _ => return None,
        };
        let precedence = match op {
            "??" | "||" => 1,
            "&&" => 2,
            "|" => 3,
            "^" => 4,
            "&" => 5,
            "==" | "!=" | "===" | "!==" => 6,
            "<" | ">" | "<=" | ">=" | "instanceof" | "in" => 7,
            "<<" | ">>" | ">>>" => 8,
            "+" | "-" => 9,
            "*" | "/" | "%" => 10,
            "**" => 11,
            _ => return None,
        };
        Some((op, precedence))
    }

    fn binary(&mut self, min: u8) -> Parsed<Expr> {
        let mut left = self.unary()?;
        while let Some((op, precedence)) = self.binary_op() {
            if precedence < min {
                break;
            }
            self.next();
            // `**` groups from the right.
            let right = self.binary(if op == "**" { precedence } else { precedence + 1 })?;
            left = match op {
                "&&" | "||" | "??" => Expr::Logical(op, Box::new(left), Box::new(right)),
                _ => Expr::Binary(op, Box::new(left), Box::new(right)),
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Parsed<Expr> {
        self.deeper()?;
        let result = self.unary_inner();
        self.depth -= 1;
        result
    }

    fn unary_inner(&mut self) -> Parsed<Expr> {
        let op: &'static str = match self.peek() {
            Token::Punct(p @ ("!" | "-" | "+" | "~")) => *p,
            Token::Punct(p @ ("++" | "--")) => {
                let op = *p;
                self.next();
                let target = self.unary()?;
                if !matches!(target, Expr::Ident(_) | Expr::Member(..)) {
                    return self.error("that can't be incremented");
                }
                return Ok(Expr::Update { op, prefix: true, target: Box::new(target) });
            }
            Token::Name(n) if n == "typeof" => "typeof",
            Token::Name(n) if n == "void" => "void",
            Token::Name(n) if n == "delete" => "delete",
            Token::Name(n) if n == "await" && !matches!(self.peek_at(1), Token::Punct(")" | "]" | "}" | "," | ";" | "=" | ":")) => {
                self.next();
                return Ok(Expr::Await(Box::new(self.unary()?)));
            }
            _ => {
                let expression = self.call_member(true)?;
                if let Token::Punct(op @ ("++" | "--")) = *self.peek()
                    && !self.tokens[self.at].newline
                {
                    if !matches!(expression, Expr::Ident(_) | Expr::Member(..)) {
                        return self.error("that can't be incremented");
                    }
                    self.next();
                    return Ok(Expr::Update { op, prefix: false, target: Box::new(expression) });
                }
                return Ok(expression);
            }
        };
        self.next();
        Ok(Expr::Unary(op, Box::new(self.unary()?)))
    }

    fn arguments(&mut self) -> Parsed<Vec<Item>> {
        let saved = core::mem::replace(&mut self.no_in, false);
        let mut items = Vec::new();
        while !self.eat(")") {
            items.push(if self.eat("...") { Item::Spread(self.assignment()?) } else { Item::Expr(self.assignment()?) });
            if !self.is(")") {
                self.expect(",")?;
            }
        }
        self.no_in = saved;
        Ok(items)
    }

    /// Members and (with `calls`) calls after a primary expression.
    fn call_member(&mut self, calls: bool) -> Parsed<Expr> {
        let mut expression = if self.eat_word("new") {
            if self.eat(".") {
                return self.error("new.target isn't supported yet");
            }
            let callee = self.call_member(false)?;
            let arguments = if self.eat("(") { self.arguments()? } else { Vec::new() };
            Expr::New(Box::new(callee), arguments)
        } else {
            self.primary()?
        };
        loop {
            if self.eat(".") {
                let name = match self.next() {
                    Token::Name(n) => n,
                    _ => {
                        self.at -= 1;
                        return self.error("expected a property name");
                    }
                };
                expression = Expr::Member(Box::new(expression), Box::new(Key::Static(Rc::from(name))), false);
            } else if self.eat("?.") {
                if self.eat("(") {
                    expression = Expr::Call(Box::new(expression), self.arguments()?, true);
                } else if self.eat("[") {
                    let key = self.expression()?;
                    self.expect("]")?;
                    expression = Expr::Member(Box::new(expression), Box::new(Key::Computed(key)), true);
                } else {
                    let name = match self.next() {
                        Token::Name(n) => n,
                        _ => return self.error("expected a property name"),
                    };
                    expression = Expr::Member(Box::new(expression), Box::new(Key::Static(Rc::from(name))), true);
                }
            } else if self.is("[") {
                self.next();
                let saved = core::mem::replace(&mut self.no_in, false);
                let key = self.expression()?;
                self.no_in = saved;
                self.expect("]")?;
                expression = Expr::Member(Box::new(expression), Box::new(Key::Computed(key)), false);
            } else if calls && self.is("(") {
                self.next();
                expression = Expr::Call(Box::new(expression), self.arguments()?, false);
            } else if matches!(self.peek(), Token::Template(..)) && !self.tokens[self.at].newline {
                return self.error("tagged templates aren't supported yet");
            } else {
                return Ok(expression);
            }
        }
    }

    fn primary(&mut self) -> Parsed<Expr> {
        match self.next() {
            Token::Number(n) => Ok(Expr::Number(n)),
            Token::String(s) => Ok(Expr::Str(Rc::from(s))),
            Token::Template(pieces, sources) => {
                let mut expressions = Vec::new();
                for source in sources {
                    let mut inner = Parser::new(&source)?;
                    inner.depth = self.depth;
                    let expression = inner.expression()?;
                    if inner.peek() != &Token::End {
                        return inner.error("expected the end of the ${...}");
                    }
                    expressions.push(expression);
                }
                Ok(Expr::Template(pieces.into_iter().map(Rc::from).collect(), expressions))
            }
            Token::Name(n) => match n.as_str() {
                "this" => Ok(Expr::This),
                "null" => Ok(Expr::Null),
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "super" => Ok(Expr::Super),
                "function" => {
                    if self.is("*") {
                        return self.error("generator functions aren't supported yet");
                    }
                    let name = if matches!(self.peek(), Token::Name(_)) { Some(self.name()?) } else { None };
                    Ok(Expr::Function(self.function(name, false, false)?))
                }
                "async" if self.is_word("function") && !self.tokens[self.at].newline => {
                    self.next();
                    if self.is("*") {
                        return self.error("async generator functions aren't supported yet");
                    }
                    let name = if matches!(self.peek(), Token::Name(_)) { Some(self.name()?) } else { None };
                    Ok(Expr::Function(self.function(name, false, true)?))
                }
                "class" => {
                    let name = if matches!(self.peek(), Token::Name(n) if n != "extends") { Some(self.name()?) } else { None };
                    Ok(Expr::Class(self.class(name)?))
                }
                word if RESERVED.contains(&word) => {
                    self.at -= 1;
                    self.error("expected an expression")
                }
                _ => Ok(Expr::Ident(Rc::from(n.as_str()))),
            },
            Token::Punct("(") => {
                let saved = core::mem::replace(&mut self.no_in, false);
                let expression = self.expression()?;
                self.no_in = saved;
                self.expect(")")?;
                Ok(expression)
            }
            Token::Punct("[") => {
                let mut items = Vec::new();
                while !self.eat("]") {
                    if self.eat(",") {
                        items.push(Item::Hole);
                        continue;
                    }
                    items.push(if self.eat("...") { Item::Spread(self.assignment()?) } else { Item::Expr(self.assignment()?) });
                    if !self.is("]") {
                        self.expect(",")?;
                    }
                }
                Ok(Expr::Array(items))
            }
            Token::Punct("{") => self.object(),
            Token::Regex(pattern, flags) => match crate::regex::Regex::new(&pattern, &flags) {
                Ok(regex) => Ok(Expr::Regex(Rc::new(regex))),
                Err(problem) => {
                    let at = self.tokens[self.at - 1].at;
                    let line = self.source[..at.min(self.source.len())].matches('\n').count() + 1;
                    Err(format!("line {line}: {problem}"))
                }
            },
            _ => {
                self.at -= 1;
                self.error("expected an expression")
            }
        }
    }

    fn object(&mut self) -> Parsed<Expr> {
        let saved = core::mem::replace(&mut self.no_in, false);
        let mut props = Vec::new();
        while !self.eat("}") {
            if self.eat("...") {
                props.push(Prop::Spread(self.assignment()?));
            } else {
                let accessor = (self.is_word("get") || self.is_word("set")) && !matches!(self.peek_at(1), Token::Punct("(" | ":" | "," | "}" | "="));
                if accessor {
                    let getter = self.next() == Token::Name(String::from("get"));
                    let key = self.property_name()?;
                    let function = self.function(None, false, false)?;
                    props.push(if getter { Prop::Getter(key, function) } else { Prop::Setter(key, function) });
                } else {
                    let is_async = self.is_word("async") && !matches!(self.peek_at(1), Token::Punct("(" | ":" | "," | "}" | "=")) && !self.tokens[self.at + 1].newline;
                    if is_async {
                        self.next();
                    }
                    if self.is("*") {
                        return self.error("generator methods aren't supported yet");
                    }
                    let shorthand = match self.peek() {
                        Token::Name(n) if matches!(self.peek_at(1), Token::Punct("," | "}" | "=")) => Some(Rc::<str>::from(n.as_str())),
                        _ => None,
                    };
                    let key = self.property_name()?;
                    if let Some(name) = shorthand {
                        // `{a}`, or `{a = 1}` (only in a pattern).
                        let value = if self.eat("=") {
                            Expr::Assign("=", Box::new(Pattern::Name(name.clone())), Box::new(self.assignment()?))
                        } else {
                            Expr::Ident(name)
                        };
                        props.push(Prop::Value(key, value));
                    } else if self.is("(") {
                        let name = if let Key::Static(n) = &key { Some(n.clone()) } else { None };
                        props.push(Prop::Value(key, Expr::Function(self.function(name, false, is_async)?)));
                    } else {
                        self.expect(":")?;
                        props.push(Prop::Value(key, self.assignment()?));
                    }
                }
            }
            if !self.is("}") {
                self.expect(",")?;
            }
        }
        self.no_in = saved;
        Ok(Expr::Object(props))
    }
}

/// The names a pattern declares.
pub fn bound_names(pattern: &Pattern, names: &mut Vec<Name>) {
    match pattern {
        Pattern::Name(name) => names.push(name.clone()),
        Pattern::Member(_) => {}
        Pattern::Object(props, rest) => {
            props.iter().for_each(|(_, p, _)| bound_names(p, names));
            if let Some(rest) = rest {
                bound_names(rest, names);
            }
        }
        Pattern::Array(items, rest) => {
            items.iter().flatten().for_each(|(p, _)| bound_names(p, names));
            if let Some(rest) = rest {
                bound_names(rest, names);
            }
        }
    }
}
