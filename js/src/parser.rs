//! Reading a script's or module's tokens into the tree in [`crate::ast`]:
//! statements, expressions by precedence, automatic semicolons, functions
//! (arrow, async, generator), classes (fields, private names, static
//! blocks, accessors), destructuring, templates (tagged too), optional
//! chaining, and `import`/`export`.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::lexer::{Lexer, P, Tok, Token};
use crate::string::JsStr;

/// How deeply expressions and statements may nest (each level uses some
/// of the program's stack).
pub const MAX_DEPTH: usize = 400;

pub type Parsed<T> = Result<T, String>;

/// What kind of code is being read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    Script,
    Module,
    /// The body of `new Function(...)` or an `eval`.
    Eval,
}

pub fn parse(source: &str, goal: Goal) -> Parsed<Program> {
    let mut p = Parser::new(source, goal)?;
    let scope = p.new_scope(if goal == Goal::Module { ScopeKind::Module } else if goal == Goal::Eval { ScopeKind::Eval } else { ScopeKind::Script });
    let mut body = Vec::new();
    p.strict = goal == Goal::Module;
    let strict = p.directives(&mut body)?;
    p.strict |= strict;
    while !p.at_eof() {
        body.push(p.statement_item()?);
    }
    let program = Program { body, scope, is_module: goal == Goal::Module, strict: p.strict, scopes: p.scopes, idents: p.idents, has_await: p.top_await };
    crate::early::check(&program)?;
    Ok(program)
}

#[derive(Clone, Copy, Default)]
struct Context {
    in_function: bool,
    in_async: bool,
    in_generator: bool,
    /// `super.x` allowed (in methods), and `super(...)` (in a derived
    /// constructor).
    super_property: bool,
    super_call: bool,
    in_class_field: bool,
}

struct Parser<'a> {
    lex: Lexer<'a>,
    tok: Token,
    ahead: VecDeque<Token>,
    /// Where the token before this one ended.
    prev_end: u32,
    goal: Goal,
    strict: bool,
    ctx: Context,
    /// Reading a `for (...)`'s start, where `in` isn't an operator.
    no_in: bool,
    depth: usize,
    /// Reading a loop's (or `with`'s) body, not inside a block there.
    in_loop_body: bool,
    scopes: Vec<(ScopeKind, Option<ScopeId>)>,
    idents: u32,
    top_await: bool,
}

const RESERVED: [&str; 36] = [
    "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "enum", "export", "extends", "false", "finally",
    "for", "function", "if", "import", "in", "instanceof", "new", "null", "return", "super", "switch", "this", "throw", "true", "try", "typeof", "var",
    "void", "while", "with",
];

const STRICT_RESERVED: [&str; 9] = ["implements", "interface", "let", "package", "private", "protected", "public", "static", "yield"];

impl<'a> Parser<'a> {
    fn new(source: &'a str, goal: Goal) -> Parsed<Parser<'a>> {
        let mut lex = Lexer::new(source);
        let tok = lex.next()?;
        Ok(Parser {
            lex,
            tok,
            ahead: VecDeque::new(),
            prev_end: 0,
            goal,
            strict: false,
            ctx: Context::default(),
            no_in: false,
            depth: 0,
            in_loop_body: false,
            scopes: Vec::new(),
            idents: 0,
            top_await: false,
        })
    }

    // Tokens.

    fn advance(&mut self) -> Parsed<Token> {
        let next = match self.ahead.pop_front() {
            Some(t) => t,
            None => self.lex.next()?,
        };
        self.prev_end = self.tok.end;
        Ok(core::mem::replace(&mut self.tok, next))
    }

    fn peek(&mut self, n: usize) -> Parsed<&Token> {
        while self.ahead.len() < n {
            let t = self.lex.next()?;
            self.ahead.push_back(t);
        }
        Ok(&self.ahead[n - 1])
    }

    fn at_eof(&self) -> bool {
        matches!(self.tok.tok, Tok::Eof)
    }

    fn is(&self, p: P) -> bool {
        matches!(self.tok.tok, Tok::Punct(q) if q == p)
    }

    fn eat(&mut self, p: P) -> Parsed<bool> {
        if self.is(p) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect(&mut self, p: P) -> Parsed<()> {
        if self.eat(p)? { Ok(()) } else { self.unexpected(&format!("expected '{}'", p.text())) }
    }

    /// The current token is this (unescaped) word.
    fn is_word(&self, word: &str) -> bool {
        matches!(&self.tok.tok, Tok::Ident(n) if !self.tok.escaped && n.as_str() == word)
    }

    fn eat_word(&mut self, word: &str) -> Parsed<bool> {
        if self.is_word(word) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect_word(&mut self, word: &str) -> Parsed<()> {
        if self.eat_word(word)? { Ok(()) } else { self.unexpected(&format!("expected '{word}'")) }
    }

    fn peek_is(&mut self, n: usize, p: P) -> Parsed<bool> {
        Ok(matches!(self.peek(n)?.tok, Tok::Punct(q) if q == p))
    }

    fn peek_word(&mut self, n: usize, word: &str) -> Parsed<bool> {
        let t = self.peek(n)?;
        Ok(matches!(&t.tok, Tok::Ident(w) if !t.escaped && w.as_str() == word))
    }

    fn line(&self) -> u32 {
        self.tok.line
    }

    fn error_at<T>(&self, at: u32, what: &str) -> Parsed<T> {
        let line = self.lex.src[..(at as usize).min(self.lex.src.len())].matches('\n').count() + 1;
        Err(format!("line {line}: {what}"))
    }

    fn unexpected<T>(&self, what: &str) -> Parsed<T> {
        let found = match &self.tok.tok {
            Tok::Eof => String::from("the end"),
            Tok::Ident(n) => format!("'{n}'"),
            Tok::Private(n) => format!("'#{n}'"),
            Tok::Punct(p) => format!("'{}'", p.text()),
            Tok::Num(_) | Tok::BigInt(_) => String::from("a number"),
            Tok::Str(_) | Tok::Template { .. } => String::from("a string"),
            Tok::Regex { .. } => String::from("a regular expression"),
        };
        self.error_at(self.tok.start, &format!("{what}, but found {found}"))
    }

    /// A semicolon, or a place one can be left out: before `}`, at the
    /// end, or at a line break.
    fn semicolon(&mut self) -> Parsed<()> {
        if self.eat(P::Semi)? || self.is(P::RBrace) || self.at_eof() || self.tok.nl_before {
            return Ok(());
        }
        self.unexpected("expected ';'")
    }

    fn deeper(&mut self) -> Parsed<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.error_at(self.tok.start, "the code nests too deeply");
        }
        Ok(())
    }

    fn new_scope(&mut self, kind: ScopeKind) -> ScopeId {
        self.scopes.push((kind, None));
        (self.scopes.len() - 1) as ScopeId
    }

    fn ident(&mut self, name: JsStr) -> Ident {
        self.idents += 1;
        Ident { name, id: self.idents - 1 }
    }

    /// Re-reads the current "/" or "/=" as a regular expression.
    fn rescan_regex(&mut self) -> Parsed<()> {
        self.ahead.clear();
        self.lex.line = self.tok.line;
        self.tok = self.lex.regex(self.tok.start as usize, self.tok.nl_before)?;
        Ok(())
    }

    /// Reads the template piece after the current "}".
    fn rescan_template(&mut self) -> Parsed<()> {
        self.ahead.clear();
        self.lex.line = self.tok.line;
        self.tok = self.lex.template_continue(self.tok.start as usize)?;
        Ok(())
    }

    // Names.

    fn is_reserved(&self, name: &str) -> bool {
        RESERVED.contains(&name)
            || (self.strict && STRICT_RESERVED.contains(&name))
            || (name == "yield" && self.ctx.in_generator)
            || (name == "await" && (self.ctx.in_async || self.goal == Goal::Module))
    }

    /// The current token is a name that can be a variable.
    fn at_binding_name(&self) -> bool {
        match &self.tok.tok {
            Tok::Ident(n) => !self.is_reserved(n) || self.tok.escaped && !RESERVED.contains(&n.as_str()),
            _ => false,
        }
    }

    fn binding_name(&mut self) -> Parsed<Ident> {
        match &self.tok.tok {
            Tok::Ident(n) if self.at_binding_name() => {
                let n = n.clone();
                if self.strict && (n.as_str() == "eval" || n.as_str() == "arguments") {
                    return self.unexpected("can't declare eval or arguments in strict code");
                }
                self.advance()?;
                Ok(self.ident(n))
            }
            _ => self.unexpected("expected a name"),
        }
    }

    /// Any name, keywords included (after `.`, in object keys...).
    fn identifier_name(&mut self) -> Parsed<JsStr> {
        match &self.tok.tok {
            Tok::Ident(n) => {
                let n = n.clone();
                self.advance()?;
                Ok(n)
            }
            _ => self.unexpected("expected a name"),
        }
    }

    // Statements.

    /// A body's leading strings ("use strict"); returns whether one was
    /// "use strict".
    fn directives(&mut self, body: &mut Vec<Stmt>) -> Parsed<bool> {
        let mut strict = false;
        let mut octal = false;
        while let Tok::Str(s) = self.tok.tok.clone() {
            // Only a whole statement that is just the string.
            let next_ends = {
                let t = self.peek(1)?;
                matches!(t.tok, Tok::Punct(P::Semi) | Tok::Punct(P::RBrace) | Tok::Eof) || t.nl_before
            };
            if !next_ends {
                break;
            }
            let raw = &self.lex.src[self.tok.start as usize + 1..self.tok.end as usize - 1];
            octal |= self.tok.octal;
            if raw == "use strict" {
                strict = true;
                self.strict = true;
            }
            if octal && self.strict {
                return self.unexpected("octal escapes aren't allowed in strict code");
            }
            let line = self.line();
            self.advance()?;
            self.semicolon()?;
            body.push(Stmt { kind: StmtKind::Expr(Expr::Str(s)), line });
        }
        Ok(strict)
    }

    /// A statement or declaration (as in a block's body).
    fn statement_item(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        if let Tok::Ident(w) = self.tok.tok.clone()
            && !self.tok.escaped
        {
            match w.as_str() {
                "function" => {
                    let f = self.function_declaration(false)?;
                    return Ok(Stmt { kind: StmtKind::Function(f), line });
                }
                "async" if self.peek_word(1, "function")? && !self.peek(1)?.nl_before => {
                    self.advance()?;
                    let f = self.function_declaration(true)?;
                    return Ok(Stmt { kind: StmtKind::Function(f), line });
                }
                "class" => {
                    self.advance()?;
                    let c = self.class(true)?;
                    return Ok(Stmt { kind: StmtKind::Class(c), line });
                }
                "const" => return self.var_statement(VarKind::Const),
                "let" if self.let_declaration()? => return self.var_statement(VarKind::Let),
                "import" if self.goal == Goal::Module && !self.peek_is(1, P::LParen)? && !self.peek_is(1, P::Dot)? => return self.import_declaration(),
                "export" if self.goal == Goal::Module => return self.export_declaration(),
                _ => {}
            }
        }
        self.statement()
    }

    /// Whether `let` here starts a declaration.
    fn let_declaration(&mut self) -> Parsed<bool> {
        let t = self.peek(1)?;
        Ok(match &t.tok {
            Tok::Punct(P::LBracket) | Tok::Punct(P::LBrace) => true,
            Tok::Ident(w) => !(t.nl_before && matches!(w.as_str(), "in" | "instanceof" | "of")) && w.as_str() != "in" && w.as_str() != "instanceof",
            _ => false,
        })
    }

    fn statement(&mut self) -> Parsed<Stmt> {
        self.deeper()?;
        let result = self.statement_inner();
        self.depth -= 1;
        result
    }

    fn statement_inner(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        let kind = match self.tok.tok.clone() {
            Tok::Punct(P::LBrace) => StmtKind::Block(self.block()?),
            Tok::Punct(P::Semi) => {
                self.advance()?;
                StmtKind::Empty
            }
            Tok::Ident(w) if !self.tok.escaped => match w.as_str() {
                "var" => return self.var_statement(VarKind::Var),
                "if" => {
                    self.advance()?;
                    self.expect(P::LParen)?;
                    let test = self.expression()?;
                    self.expect(P::RParen)?;
                    let then = self.if_body()?;
                    let otherwise = if self.eat_word("else")? { Some(Box::new(self.if_body()?)) } else { None };
                    StmtKind::If(test, Box::new(then), otherwise)
                }
                "for" => return self.for_statement(),
                "while" => {
                    self.advance()?;
                    self.expect(P::LParen)?;
                    let test = self.expression()?;
                    self.expect(P::RParen)?;
                    StmtKind::While(test, Box::new(self.sub_statement()?))
                }
                "do" => {
                    self.advance()?;
                    let body = self.sub_statement()?;
                    self.expect_word("while")?;
                    self.expect(P::LParen)?;
                    let test = self.expression()?;
                    self.expect(P::RParen)?;
                    // The semicolon after do-while may always be left out.
                    self.eat(P::Semi)?;
                    StmtKind::DoWhile(Box::new(body), test)
                }
                "return" => {
                    if !self.ctx.in_function {
                        return self.unexpected("return is only allowed in a function");
                    }
                    self.advance()?;
                    let value = if self.is(P::Semi) || self.is(P::RBrace) || self.at_eof() || self.tok.nl_before { None } else { Some(self.expression()?) };
                    self.semicolon()?;
                    StmtKind::Return(value)
                }
                "break" | "continue" => {
                    let is_break = w.as_str() == "break";
                    self.advance()?;
                    let label = match &self.tok.tok {
                        Tok::Ident(l) if !self.tok.nl_before && !self.is_reserved(l) => {
                            let l = l.clone();
                            self.advance()?;
                            Some(l)
                        }
                        _ => None,
                    };
                    self.semicolon()?;
                    if is_break { StmtKind::Break(label) } else { StmtKind::Continue(label) }
                }
                "throw" => {
                    self.advance()?;
                    if self.tok.nl_before {
                        return self.unexpected("expected an expression after throw");
                    }
                    let value = self.expression()?;
                    self.semicolon()?;
                    StmtKind::Throw(value)
                }
                "try" => return self.try_statement(),
                "switch" => {
                    self.advance()?;
                    self.expect(P::LParen)?;
                    let value = self.expression()?;
                    self.expect(P::RParen)?;
                    self.expect(P::LBrace)?;
                    let scope = self.new_scope(ScopeKind::Block);
                    let mut cases = Vec::new();
                    let mut seen_default = false;
                    while !self.eat(P::RBrace)? {
                        let test = if self.eat_word("case")? {
                            Some(self.expression()?)
                        } else if self.eat_word("default")? {
                            if seen_default {
                                return self.unexpected("more than one default in a switch");
                            }
                            seen_default = true;
                            None
                        } else {
                            return self.unexpected("expected 'case' or 'default'");
                        };
                        self.expect(P::Colon)?;
                        let mut body = Vec::new();
                        while !self.is(P::RBrace) && !self.is_word("case") && !self.is_word("default") {
                            if self.at_eof() {
                                return self.unexpected("expected '}'");
                            }
                            body.push(self.statement_item()?);
                        }
                        cases.push((test, body));
                    }
                    StmtKind::Switch(value, scope, cases)
                }
                "with" => {
                    if self.strict {
                        return self.unexpected("with isn't allowed in strict code");
                    }
                    self.advance()?;
                    self.expect(P::LParen)?;
                    let object = self.expression()?;
                    self.expect(P::RParen)?;
                    let scope = self.new_scope(ScopeKind::With);
                    StmtKind::With(object, Box::new(self.sub_statement()?), scope)
                }
                "debugger" => {
                    self.advance()?;
                    self.semicolon()?;
                    StmtKind::Debugger
                }
                // Declarations aren't statements (`if (x) class C {}`).
                "function" | "class" => return self.unexpected("a declaration isn't allowed here (only in a block)"),
                "let" if self.peek_is(1, P::LBracket)? => return self.unexpected("a declaration isn't allowed here (only in a block)"),
                _ if self.peek_is(1, P::Colon)? && !self.is_reserved(&w) => {
                    let label = w.clone();
                    self.advance()?;
                    self.advance()?;
                    // `label: function f() {}` (sloppy only) is allowed,
                    // but not in a loop's body.
                    let body = if self.is_word("function") {
                        if self.strict || self.in_loop_body {
                            return self.unexpected("a labeled function declaration isn't allowed here");
                        }
                        let f = self.function_declaration(false)?;
                        if f.is_generator {
                            return self.unexpected("a labeled generator declaration isn't allowed");
                        }
                        Stmt { kind: StmtKind::Function(f), line }
                    } else {
                        self.statement()?
                    };
                    StmtKind::Labeled(label, Box::new(body))
                }
                _ => return self.expression_statement(),
            },
            _ => return self.expression_statement(),
        };
        Ok(Stmt { kind, line })
    }

    /// The body of an `if`: a statement, where sloppy code may also
    /// declare a (plain) function.
    fn if_body(&mut self) -> Parsed<Stmt> {
        if self.is_word("function") && !self.strict {
            let line = self.line();
            let scope = self.new_scope(ScopeKind::Block);
            let f = self.function_declaration(false)?;
            if f.is_generator {
                return self.unexpected("a generator declaration isn't allowed here (only in a block)");
            }
            return Ok(Stmt { kind: StmtKind::Block(Block { body: vec![Stmt { kind: StmtKind::Function(f), line }], scope }), line });
        }
        self.sub_statement()
    }

    /// The body of a loop or `with`: a statement.
    fn sub_statement(&mut self) -> Parsed<Stmt> {
        let saved = core::mem::replace(&mut self.in_loop_body, true);
        let r = self.statement();
        self.in_loop_body = saved;
        r
    }

    fn expression_statement(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        let e = self.expression()?;
        self.semicolon()?;
        Ok(Stmt { kind: StmtKind::Expr(e), line })
    }

    fn block(&mut self) -> Parsed<Block> {
        self.expect(P::LBrace)?;
        let scope = self.new_scope(ScopeKind::Block);
        let mut body = Vec::new();
        let saved = core::mem::replace(&mut self.in_loop_body, false);
        while !self.eat(P::RBrace)? {
            if self.at_eof() {
                return self.unexpected("expected '}'");
            }
            body.push(self.statement_item()?);
        }
        self.in_loop_body = saved;
        Ok(Block { body, scope })
    }

    fn var_statement(&mut self, kind: VarKind) -> Parsed<Stmt> {
        let line = self.line();
        self.advance()?;
        let list = self.declarations(kind)?;
        self.semicolon()?;
        Ok(Stmt { kind: StmtKind::Var(kind, list), line })
    }

    fn declarations(&mut self, kind: VarKind) -> Parsed<Vec<(Target, Option<Expr>)>> {
        let mut list = Vec::new();
        loop {
            let target = self.binding_target()?;
            let init = if self.eat(P::Assign)? { Some(self.assignment()?) } else { None };
            if init.is_none() && !self.is_word("in") && !self.is_word("of") {
                if kind == VarKind::Const {
                    return self.unexpected("expected '=' after a const's name");
                }
                if !matches!(target, Target::Ident(_)) {
                    return self.unexpected("expected '=' after a pattern");
                }
            }
            list.push((target, init));
            if !self.eat(P::Comma)? {
                return Ok(list);
            }
        }
    }

    fn for_statement(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        self.advance()?;
        let is_await = if self.is_word("await") && (self.ctx.in_async || (!self.ctx.in_function)) {
            self.advance()?;
            if !self.ctx.in_function {
                self.top_await = true;
            }
            true
        } else {
            false
        };
        self.expect(P::LParen)?;
        let scope = self.new_scope(ScopeKind::Block);
        let kind = if self.is_word("var") {
            Some(VarKind::Var)
        } else if self.is_word("const") {
            Some(VarKind::Const)
        } else if self.is_word("let") && self.let_declaration()? {
            Some(VarKind::Let)
        } else {
            None
        };
        let init = if self.is(P::Semi) {
            None
        } else if let Some(kind) = kind {
            self.advance()?;
            self.no_in = true;
            let list = self.declarations(kind);
            self.no_in = false;
            let mut list = list?;
            if (self.is_word("of") || self.is_word("in")) && list.len() == 1 {
                let of = self.is_word("of");
                self.advance()?;
                let (target, init) = list.pop().unwrap();
                if init.is_some() && (of || kind != VarKind::Var || self.strict) {
                    return self.unexpected("a for-in/of variable can't have a starting value");
                }
                let right = if of { self.assignment()? } else { self.expression()? };
                self.expect(P::RParen)?;
                let body = Box::new(self.sub_statement()?);
                let left = ForLeft::Declare(kind, target);
                let kind = if of { StmtKind::ForOf { left, right, body, scope, is_await } } else { StmtKind::ForIn { left, right, body, scope } };
                return Ok(Stmt { kind, line });
            }
            Some(ForInit::Var(kind, list))
        } else {
            let starts_with_let = self.is_word("let");
            let starts_with_async = self.is_word("async") && !self.tok.escaped;
            self.no_in = true;
            let e = self.expression();
            self.no_in = false;
            let e = e?;
            if self.is_word("of") || self.is_word("in") {
                let of = self.is_word("of");
                if of && starts_with_let {
                    return self.unexpected("for (let of ...) needs a name after let");
                }
                if of && starts_with_async && matches!(e, Expr::Ident(_)) && !is_await {
                    return self.unexpected("for (async of ...) isn't allowed");
                }
                self.advance()?;
                let target = self.to_target(e, false)?;
                let right = if of { self.assignment()? } else { self.expression()? };
                self.expect(P::RParen)?;
                let body = Box::new(self.sub_statement()?);
                let left = ForLeft::Target(target);
                let kind = if of { StmtKind::ForOf { left, right, body, scope, is_await } } else { StmtKind::ForIn { left, right, body, scope } };
                return Ok(Stmt { kind, line });
            }
            Some(ForInit::Expr(e))
        };
        if is_await {
            return self.unexpected("for await needs 'of'");
        }
        self.expect(P::Semi)?;
        let test = if self.is(P::Semi) { None } else { Some(self.expression()?) };
        self.expect(P::Semi)?;
        let update = if self.is(P::RParen) { None } else { Some(self.expression()?) };
        self.expect(P::RParen)?;
        let body = Box::new(self.sub_statement()?);
        Ok(Stmt { kind: StmtKind::For { init, test, update, body, scope }, line })
    }

    fn try_statement(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        self.advance()?;
        let block = self.block()?;
        let catch = if self.eat_word("catch")? {
            let scope = self.new_scope(ScopeKind::Catch);
            let param = if self.eat(P::LParen)? {
                let t = self.binding_target()?;
                self.expect(P::RParen)?;
                Some(t)
            } else {
                None
            };
            let body = self.block()?;
            Some(Catch { param, body, scope })
        } else {
            None
        };
        let finally = if self.eat_word("finally")? { Some(self.block()?) } else { None };
        if catch.is_none() && finally.is_none() {
            return self.unexpected("expected 'catch' or 'finally'");
        }
        Ok(Stmt { kind: StmtKind::Try(block, catch, finally), line })
    }

    // Patterns.

    /// A name or a destructuring pattern being declared.
    fn binding_target(&mut self) -> Parsed<Target> {
        match &self.tok.tok {
            Tok::Punct(P::LBracket) => {
                self.advance()?;
                let mut items = Vec::new();
                let mut rest = None;
                loop {
                    if self.eat(P::RBracket)? {
                        break;
                    }
                    if self.eat(P::Comma)? {
                        items.push(None);
                        continue;
                    }
                    if self.eat(P::Ellipsis)? {
                        rest = Some(Box::new(self.binding_target()?));
                        self.eat(P::Comma)?;
                        self.expect(P::RBracket)?;
                        break;
                    }
                    let target = self.binding_target()?;
                    let default = if self.eat(P::Assign)? { Some(self.assignment()?) } else { None };
                    items.push(Some(PatElem { target, default }));
                    if !self.is(P::RBracket) {
                        self.expect(P::Comma)?;
                    }
                }
                Ok(Target::Array(items, rest))
            }
            Tok::Punct(P::LBrace) => {
                self.advance()?;
                let mut props = Vec::new();
                let mut rest = None;
                while !self.eat(P::RBrace)? {
                    if self.eat(P::Ellipsis)? {
                        rest = Some(Box::new(Target::Ident(self.binding_name()?)));
                        self.eat(P::Comma)?;
                        self.expect(P::RBrace)?;
                        break;
                    }
                    let shorthand = self.at_binding_name() && matches!(self.peek(1)?.tok, Tok::Punct(P::Comma | P::RBrace | P::Assign));
                    let (key, value) = if shorthand {
                        let id = self.binding_name()?;
                        (PropName::Name(id.name.clone()), Target::Ident(id))
                    } else {
                        let key = self.property_name()?;
                        self.expect(P::Colon)?;
                        (key, self.binding_target()?)
                    };
                    let default = if self.eat(P::Assign)? { Some(self.assignment()?) } else { None };
                    props.push(PatProp { key, value, default });
                    if !self.is(P::RBrace) {
                        self.expect(P::Comma)?;
                    }
                }
                Ok(Target::Object(props, rest))
            }
            _ => Ok(Target::Ident(self.binding_name()?)),
        }
    }

    /// Strict code can't assign to `eval` or `arguments`.
    fn check_strict_target(&self, target: &Expr) -> Parsed<()> {
        if self.strict
            && let Expr::Ident(id) = target
            && (id.name.as_str() == "eval" || id.name.as_str() == "arguments")
        {
            return self.error_at(self.tok.start, "can't assign to eval or arguments in strict code");
        }
        Ok(())
    }

    /// An expression read as what's assigned to (`[a, b] = ...`, or
    /// arrow parameters when `binding`).
    fn to_target(&mut self, e: Expr, binding: bool) -> Parsed<Target> {
        Ok(match e {
            Expr::Ident(id) => {
                if self.strict && (id.name.as_str() == "eval" || id.name.as_str() == "arguments") {
                    return self.error_at(self.tok.start, "can't assign to eval or arguments in strict code");
                }
                Target::Ident(id)
            }
            Expr::Member(..) if !binding => Target::Member(e),
            Expr::Paren(inner) if !binding && matches!(*inner, Expr::Ident(_) | Expr::Member(..) | Expr::Paren(_)) => self.to_target(*inner, binding)?,
            Expr::Array(items) => {
                let mut out = Vec::new();
                let mut rest = None;
                let count = items.len();
                for (i, item) in items.into_iter().enumerate() {
                    match item {
                        Item::Hole => out.push(None),
                        Item::Spread(e) => {
                            if i + 1 != count {
                                return self.error_at(self.tok.start, "a rest element must be last");
                            }
                            rest = Some(Box::new(self.to_target(e, binding)?));
                        }
                        Item::Expr(e) => out.push(Some(self.to_elem(e, binding)?)),
                    }
                }
                Target::Array(out, rest)
            }
            Expr::Object(props) => {
                let mut out = Vec::new();
                let mut rest = None;
                let count = props.len();
                for (i, prop) in props.into_iter().enumerate() {
                    match prop {
                        Prop::Value(key, value) => {
                            let elem = self.to_elem(value, binding)?;
                            out.push(PatProp { key, value: elem.target, default: elem.default });
                        }
                        Prop::Proto(value) => {
                            let elem = self.to_elem(value, binding)?;
                            out.push(PatProp { key: PropName::Name(JsStr::new("__proto__")), value: elem.target, default: elem.default });
                        }
                        Prop::Shorthand(id) => {
                            if self.strict && (id.name.as_str() == "eval" || id.name.as_str() == "arguments") {
                                return self.error_at(self.tok.start, "can't assign to eval or arguments in strict code");
                            }
                            out.push(PatProp { key: PropName::Name(id.name.clone()), value: Target::Ident(id), default: None })
                        }
                        Prop::CoverInit(id, default) => {
                            if self.strict && (id.name.as_str() == "eval" || id.name.as_str() == "arguments") {
                                return self.error_at(self.tok.start, "can't assign to eval or arguments in strict code");
                            }
                            out.push(PatProp { key: PropName::Name(id.name.clone()), value: Target::Ident(id), default: Some(default) })
                        }
                        Prop::Spread(e) => {
                            if i + 1 != count {
                                return self.error_at(self.tok.start, "a rest property must be last");
                            }
                            rest = Some(Box::new(self.to_target(e, binding)?));
                        }
                        Prop::Method(..) => return self.error_at(self.tok.start, "invalid destructuring target"),
                    }
                }
                Target::Object(out, rest)
            }
            Expr::Assign(AssignOp::Assign, ..) => return self.error_at(self.tok.start, "invalid destructuring target"),
            _ => return self.error_at(self.tok.start, "invalid assignment target"),
        })
    }

    fn to_elem(&mut self, e: Expr, binding: bool) -> Parsed<PatElem> {
        match e {
            Expr::Assign(AssignOp::Assign, target, default) => Ok(PatElem { target: *target, default: Some(*default) }),
            other => Ok(PatElem { target: self.to_target(other, binding)?, default: None }),
        }
    }

    /// Checks no `{ a = 1 }` is left in what turned out to be a literal.
    fn check_no_cover(&self, e: &Expr) -> Parsed<()> {
        match e {
            Expr::Object(props) => {
                for p in props {
                    match p {
                        Prop::CoverInit(..) => return self.error_at(self.tok.start, "invalid shorthand property initializer"),
                        Prop::Value(_, v) | Prop::Proto(v) | Prop::Spread(v) => self.check_no_cover(v)?,
                        _ => {}
                    }
                }
            }
            Expr::Array(items) => {
                for item in items {
                    if let Item::Expr(e) | Item::Spread(e) = item {
                        self.check_no_cover(e)?;
                    }
                }
            }
            Expr::Paren(inner) => self.check_no_cover(inner)?,
            _ => {}
        }
        Ok(())
    }

    // Expressions.

    fn expression(&mut self) -> Parsed<Expr> {
        let first = self.assignment()?;
        if !self.is(P::Comma) {
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat(P::Comma)? {
            list.push(self.assignment()?);
        }
        Ok(Expr::Seq(list))
    }

    fn assignment(&mut self) -> Parsed<Expr> {
        self.deeper()?;
        let result = self.assignment_inner();
        self.depth -= 1;
        let e = result?;
        Ok(e)
    }

    fn assignment_inner(&mut self) -> Parsed<Expr> {
        // Arrow functions.
        if let Tok::Ident(name) = &self.tok.tok {
            let name = name.clone();
            if !self.tok.escaped && name.as_str() == "async" && !self.peek(1)?.nl_before {
                let next_is_name = matches!(&self.peek(1)?.tok, Tok::Ident(_));
                if next_is_name && self.peek_is(2, P::Arrow)? && !self.peek(2)?.nl_before {
                    let start = self.tok.start;
                    self.advance()?;
                    let param = self.binding_name_async()?;
                    return self.arrow_body(start, vec![Param { target: Target::Ident(param), default: None }], None, true, true);
                }
            }
            if self.peek_is(1, P::Arrow)? && !self.peek(1)?.nl_before && self.at_binding_name() {
                let start = self.tok.start;
                let param = self.binding_name()?;
                return self.arrow_body(start, vec![Param { target: Target::Ident(param), default: None }], None, false, true);
            }
            if name.as_str() == "yield" && self.ctx.in_generator && !self.tok.escaped {
                return self.yield_expression();
            }
        }
        let start_token = self.tok.start;
        let starts_paren = self.is(P::LParen);
        let left = self.conditional()?;
        if self.is(P::Arrow) {
            // `(a, b) => ...` or `async (a) => ...`, read first as an
            // expression.
            if self.tok.nl_before {
                return self.unexpected("no line break is allowed before =>");
            }
            return match left {
                Expr::Paren(inner) if starts_paren => {
                    let items = match *inner {
                        Expr::Seq(list) => list,
                        other => vec![other],
                    };
                    self.arrow_from(start_token, items, false)
                }
                Expr::Call(callee, args, false) if matches!(&*callee, Expr::Ident(id) if id.name.as_str() == "async") => {
                    let mut items = Vec::new();
                    let mut rest = None;
                    let count = args.len();
                    for (i, a) in args.into_iter().enumerate() {
                        match a {
                            Item::Expr(e) => items.push(e),
                            Item::Spread(e) if i + 1 == count => rest = Some(e),
                            _ => return self.unexpected("invalid arrow function parameters"),
                        }
                    }
                    let mut params = Vec::new();
                    for e in items {
                        let elem = self.to_elem(e, true)?;
                        params.push(Param { target: elem.target, default: elem.default });
                    }
                    let rest = match rest {
                        Some(e) => Some(self.to_target(e, true)?),
                        None => None,
                    };
                    self.arrow_body(start_token, params, rest, true, false)
                }
                Expr::ArrowParams(list, rest) if starts_paren => {
                    let mut params = Vec::new();
                    for e in list {
                        let elem = self.to_elem(e, true)?;
                        params.push(Param { target: elem.target, default: elem.default });
                    }
                    let rest = match rest {
                        Some(e) => Some(self.to_target(*e, true)?),
                        None => None,
                    };
                    self.arrow_body(start_token, params, rest, false, false)
                }
                _ => self.unexpected("invalid arrow function parameters"),
            };
        }
        if let Expr::ArrowParams(..) = left {
            return self.unexpected("expected '=>'");
        }
        let op = match self.tok.tok {
            Tok::Punct(p) => match p {
                P::Assign => Some(AssignOp::Assign),
                P::PlusAssign => Some(AssignOp::Op(BinOp::Add)),
                P::MinusAssign => Some(AssignOp::Op(BinOp::Sub)),
                P::StarAssign => Some(AssignOp::Op(BinOp::Mul)),
                P::SlashAssign => Some(AssignOp::Op(BinOp::Div)),
                P::PercentAssign => Some(AssignOp::Op(BinOp::Mod)),
                P::StarStarAssign => Some(AssignOp::Op(BinOp::Exp)),
                P::ShlAssign => Some(AssignOp::Op(BinOp::Shl)),
                P::ShrAssign => Some(AssignOp::Op(BinOp::Shr)),
                P::UShrAssign => Some(AssignOp::Op(BinOp::UShr)),
                P::AmpAssign => Some(AssignOp::Op(BinOp::BitAnd)),
                P::PipeAssign => Some(AssignOp::Op(BinOp::BitOr)),
                P::CaretAssign => Some(AssignOp::Op(BinOp::BitXor)),
                P::AndAssign => Some(AssignOp::Logic(LogicOp::And)),
                P::OrAssign => Some(AssignOp::Logic(LogicOp::Or)),
                P::NullishAssign => Some(AssignOp::Logic(LogicOp::Nullish)),
                _ => None,
            },
            _ => None,
        };
        let Some(op) = op else {
            self.check_no_cover(&left)?;
            return Ok(strip_parens(left));
        };
        let target = if op == AssignOp::Assign {
            self.to_target(left, false)?
        } else {
            match strip_parens(left) {
                e @ (Expr::Ident(_) | Expr::Member(..)) => self.to_target(e, false)?,
                _ => return self.error_at(start_token, "invalid assignment target"),
            }
        };
        self.advance()?;
        let value = self.assignment()?;
        Ok(Expr::Assign(op, Box::new(target), Box::new(value)))
    }

    fn binding_name_async(&mut self) -> Parsed<Ident> {
        let saved = self.ctx.in_async;
        self.ctx.in_async = true;
        let result = self.binding_name();
        self.ctx.in_async = saved;
        result
    }

    fn arrow_from(&mut self, start: u32, items: Vec<Expr>, is_async: bool) -> Parsed<Expr> {
        let mut params = Vec::new();
        for e in items {
            let elem = self.to_elem(e, true)?;
            params.push(Param { target: elem.target, default: elem.default });
        }
        self.arrow_body(start, params, None, is_async, false)
    }

    /// After an arrow function's parameters: `=> body`.
    fn arrow_body(&mut self, start: u32, params: Vec<Param>, rest: Option<Target>, is_async: bool, simple: bool) -> Parsed<Expr> {
        let line = self.line();
        self.expect(P::Arrow)?;
        let scope = self.new_scope(ScopeKind::Function);
        let saved = self.ctx;
        self.ctx.in_function = true;
        self.ctx.in_async = is_async;
        self.ctx.in_generator = false;
        let simple_params = simple || (rest.is_none() && params.iter().all(|p| p.default.is_none() && matches!(p.target, Target::Ident(_))));
        let saved_strict = self.strict;
        let saved_loop = core::mem::replace(&mut self.in_loop_body, false);
        let (body, expr_body) = if self.is(P::LBrace) {
            self.advance()?;
            let mut body = Vec::new();
            let strict = self.directives(&mut body)?;
            if strict && !simple_params {
                return self.unexpected("'use strict' isn't allowed with these parameters");
            }
            while !self.eat(P::RBrace)? {
                if self.at_eof() {
                    return self.unexpected("expected '}'");
                }
                body.push(self.statement_item()?);
            }
            (body, None)
        } else {
            let saved_no_in = self.no_in;
            let e = self.assignment()?;
            self.no_in = saved_no_in;
            (Vec::new(), Some(Box::new(e)))
        };
        let strict = self.strict;
        self.strict = saved_strict;
        self.ctx = saved;
        self.in_loop_body = saved_loop;
        let f = Function {
            name: None,
            self_name: None,
            params,
            rest,
            body,
            expr_body,
            kind: FuncKind::Arrow,
            is_async,
            is_generator: false,
            strict,
            simple_params,
            scope,
            start,
            end: self.prev_end,
            line,
        };
        Ok(Expr::Function(Rc::new(f)))
    }

    fn yield_expression(&mut self) -> Parsed<Expr> {
        if self.ctx.in_class_field {
            return self.unexpected("yield isn't allowed here");
        }
        self.advance()?;
        let delegate = !self.tok.nl_before && self.eat(P::Star)?;
        let ends = self.tok.nl_before && !delegate
            || matches!(self.tok.tok, Tok::Punct(P::RParen | P::RBracket | P::RBrace | P::Comma | P::Semi | P::Colon) | Tok::Eof)
            || self.is_word("in") && !delegate;
        let arg = if ends { None } else { Some(Box::new(self.assignment()?)) };
        Ok(Expr::Yield(arg, delegate))
    }

    fn conditional(&mut self) -> Parsed<Expr> {
        let test = self.binary(0)?;
        if !self.is(P::Question) {
            return Ok(test);
        }
        self.advance()?;
        let saved = self.no_in;
        self.no_in = false;
        let then = self.assignment()?;
        self.no_in = saved;
        self.expect(P::Colon)?;
        let otherwise = self.assignment()?;
        Ok(Expr::Cond(Box::new(strip_parens(test)), Box::new(then), Box::new(otherwise)))
    }

    /// The binary operator here and its precedence.
    fn binary_op(&self) -> Option<(BinOrLogic, u8)> {
        use BinOrLogic::*;
        let op = match &self.tok.tok {
            Tok::Punct(p) => match p {
                P::Nullish => (L(LogicOp::Nullish), 1),
                P::OrOr => (L(LogicOp::Or), 2),
                P::AndAnd => (L(LogicOp::And), 3),
                P::Pipe => (B(BinOp::BitOr), 4),
                P::Caret => (B(BinOp::BitXor), 5),
                P::Amp => (B(BinOp::BitAnd), 6),
                P::Eq => (B(BinOp::Eq), 7),
                P::Ne => (B(BinOp::Ne), 7),
                P::StrictEq => (B(BinOp::StrictEq), 7),
                P::StrictNe => (B(BinOp::StrictNe), 7),
                P::Lt => (B(BinOp::Lt), 8),
                P::Gt => (B(BinOp::Gt), 8),
                P::Le => (B(BinOp::Le), 8),
                P::Ge => (B(BinOp::Ge), 8),
                P::Shl => (B(BinOp::Shl), 9),
                P::Shr => (B(BinOp::Shr), 9),
                P::UShr => (B(BinOp::UShr), 9),
                P::Plus => (B(BinOp::Add), 10),
                P::Minus => (B(BinOp::Sub), 10),
                P::Star => (B(BinOp::Mul), 11),
                P::Slash => (B(BinOp::Div), 11),
                P::Percent => (B(BinOp::Mod), 11),
                P::StarStar => (B(BinOp::Exp), 12),
                _ => return None,
            },
            Tok::Ident(w) if !self.tok.escaped => match w.as_str() {
                "instanceof" => (B(BinOp::InstanceOf), 8),
                "in" if !self.no_in => (B(BinOp::In), 8),
                _ => return None,
            },
            _ => return None,
        };
        Some(op)
    }

    fn binary(&mut self, min: u8) -> Parsed<Expr> {
        // `#x in obj`.
        let mut left = if let Tok::Private(name) = &self.tok.tok {
            let name = name.clone();
            self.advance()?;
            if !self.is_word("in") || min > 8 {
                return self.unexpected("expected 'in' after a private name");
            }
            self.advance()?;
            let right = self.binary(9)?;
            Expr::PrivateIn(name, Box::new(right))
        } else {
            self.unary()?
        };
        while let Some((op, precedence)) = self.binary_op() {
            if precedence < min {
                break;
            }
            if let BinOrLogic::B(BinOp::Exp) = op
                && let Expr::Unary(..) = left
            {
                return self.unexpected("wrap the unary expression before ** in parentheses");
            }
            self.advance()?;
            // ** groups to the right; the others to the left.
            let next_min = if precedence == 12 { precedence } else { precedence + 1 };
            let right = self.binary(next_min)?;
            left = match op {
                BinOrLogic::B(op) => Expr::Binary(op, Box::new(strip_parens(left)), Box::new(strip_parens(right))),
                BinOrLogic::L(op) => {
                    // ?? can't mix with && or || unparenthesized.
                    let mixes = |e: &Expr| matches!(e, Expr::Logical(o, ..) if (*o == LogicOp::Nullish) != (op == LogicOp::Nullish));
                    if mixes(&left) || mixes(&right) {
                        return self.unexpected("?? can't be mixed with && or || without parentheses");
                    }
                    Expr::Logical(op, Box::new(strip_parens(left)), Box::new(strip_parens(right)))
                }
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
        let op = match &self.tok.tok {
            Tok::Punct(P::Minus) => Some(UnOp::Neg),
            Tok::Punct(P::Plus) => Some(UnOp::Plus),
            Tok::Punct(P::Bang) => Some(UnOp::Not),
            Tok::Punct(P::Tilde) => Some(UnOp::BitNot),
            Tok::Ident(w) if !self.tok.escaped => match w.as_str() {
                "typeof" => Some(UnOp::Typeof),
                "void" => Some(UnOp::Void),
                "delete" => Some(UnOp::Delete),
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.advance()?;
            let operand = strip_parens(self.unary()?);
            if op == UnOp::Delete && self.strict && matches!(operand, Expr::Ident(_)) {
                return self.unexpected("can't delete a variable in strict code");
            }
            if op == UnOp::Delete && matches!(&operand, Expr::Member(_, Member::Private(_), _)) {
                return self.unexpected("can't delete a private field");
            }
            return Ok(Expr::Unary(op, Box::new(operand)));
        }
        if self.is(P::Inc) || self.is(P::Dec) {
            let inc = self.is(P::Inc);
            self.advance()?;
            let target = strip_parens(self.unary()?);
            if !matches!(target, Expr::Ident(_) | Expr::Member(..)) {
                return self.unexpected("invalid target for ++ or --");
            }
            self.check_strict_target(&target)?;
            return Ok(Expr::Update { inc, prefix: true, target: Box::new(target) });
        }
        if self.is_word("await") && (self.ctx.in_async || (!self.ctx.in_function && self.goal != Goal::Eval)) && !self.ctx.in_class_field {
            // At a script's top level, `await` waits (as consoles allow)
            // unless it's plainly a name.
            let is_operator = self.ctx.in_async || {
                let t = self.peek(1)?;
                !t.nl_before && !matches!(t.tok, Tok::Punct(P::Assign | P::Semi | P::RParen | P::Comma | P::Dot | P::RBracket | P::RBrace | P::Colon) | Tok::Eof)
            };
            if is_operator {
                self.advance()?;
                if !self.ctx.in_function {
                    self.top_await = true;
                }
                let operand = self.unary()?;
                return Ok(Expr::Await(Box::new(strip_parens(operand))));
            }
        }
        let e = self.left_hand_side()?;
        if (self.is(P::Inc) || self.is(P::Dec)) && !self.tok.nl_before {
            let inc = self.is(P::Inc);
            let target = strip_parens(e);
            if !matches!(target, Expr::Ident(_) | Expr::Member(..)) {
                return self.unexpected("invalid target for ++ or --");
            }
            self.check_strict_target(&target)?;
            self.advance()?;
            return Ok(Expr::Update { inc, prefix: false, target: Box::new(target) });
        }
        Ok(e)
    }

    fn arguments(&mut self) -> Parsed<Vec<Item>> {
        self.expect(P::LParen)?;
        let saved = self.no_in;
        self.no_in = false;
        let mut items = Vec::new();
        while !self.eat(P::RParen)? {
            if self.eat(P::Ellipsis)? {
                items.push(Item::Spread(self.assignment()?));
            } else {
                items.push(Item::Expr(self.assignment()?));
            }
            if !self.is(P::RParen) {
                self.expect(P::Comma)?;
            }
        }
        self.no_in = saved;
        Ok(items)
    }

    /// Member accesses, calls, `new`, optional chains and tagged
    /// templates.
    fn left_hand_side(&mut self) -> Parsed<Expr> {
        let mut e = if self.is_word("new") {
            self.new_expression()?
        } else if self.is_word("super") {
            self.advance()?;
            if self.is(P::LParen) {
                if !self.ctx.super_call {
                    return self.unexpected("super() is only allowed in a derived class's constructor");
                }
                let args = self.arguments()?;
                Expr::Call(Box::new(Expr::Super), args, false)
            } else if self.is(P::Dot) || self.is(P::LBracket) {
                if !self.ctx.super_property {
                    return self.unexpected("super is only allowed in methods");
                }
                Expr::Super
            } else {
                return self.unexpected("expected '(' or '.' after super");
            }
        } else if self.is_word("import") {
            self.advance()?;
            if self.eat(P::Dot)? {
                let meta = self.identifier_name()?;
                if meta.as_str() != "meta" || self.goal != Goal::Module {
                    return self.unexpected("import.meta is only allowed in modules");
                }
                Expr::ImportMeta
            } else {
                self.expect(P::LParen)?;
                let saved = self.no_in;
                self.no_in = false;
                let specifier = self.assignment()?;
                // An options argument may follow (ignored).
                if self.eat(P::Comma)? && !self.is(P::RParen) {
                    self.assignment()?;
                    self.eat(P::Comma)?;
                }
                self.no_in = saved;
                self.expect(P::RParen)?;
                Expr::Import(Box::new(specifier))
            }
        } else {
            self.primary()?
        };
        let mut in_chain = false;
        loop {
            match &self.tok.tok {
                Tok::Punct(P::Dot) => {
                    self.advance()?;
                    e = match &self.tok.tok {
                        Tok::Private(name) => {
                            let name = name.clone();
                            self.advance()?;
                            Expr::Member(Box::new(strip_parens(e)), Member::Private(name), false)
                        }
                        _ => {
                            let name = self.identifier_name()?;
                            Expr::Member(Box::new(strip_parens(e)), Member::Name(name), false)
                        }
                    };
                }
                Tok::Punct(P::QuestionDot) => {
                    self.advance()?;
                    in_chain = true;
                    e = match &self.tok.tok {
                        Tok::Punct(P::LParen) => {
                            let args = self.arguments()?;
                            Expr::Call(Box::new(strip_parens(e)), args, true)
                        }
                        Tok::Punct(P::LBracket) => {
                            self.advance()?;
                            let saved = self.no_in;
                            self.no_in = false;
                            let key = self.expression()?;
                            self.no_in = saved;
                            self.expect(P::RBracket)?;
                            Expr::Member(Box::new(strip_parens(e)), Member::Computed(Box::new(key)), true)
                        }
                        Tok::Private(name) => {
                            let name = name.clone();
                            self.advance()?;
                            Expr::Member(Box::new(strip_parens(e)), Member::Private(name), true)
                        }
                        Tok::Template { .. } => return self.unexpected("a tagged template can't be in an optional chain"),
                        _ => {
                            let name = self.identifier_name()?;
                            Expr::Member(Box::new(strip_parens(e)), Member::Name(name), true)
                        }
                    };
                }
                Tok::Punct(P::LBracket) => {
                    self.advance()?;
                    let saved = self.no_in;
                    self.no_in = false;
                    let key = self.expression()?;
                    self.no_in = saved;
                    self.expect(P::RBracket)?;
                    e = Expr::Member(Box::new(strip_parens(e)), Member::Computed(Box::new(key)), false);
                }
                Tok::Punct(P::LParen) => {
                    let args = self.arguments()?;
                    e = Expr::Call(Box::new(strip_parens(e)), args, false);
                }
                Tok::Template { .. } => {
                    if in_chain {
                        return self.unexpected("a tagged template can't be in an optional chain");
                    }
                    let t = self.template(true)?;
                    e = Expr::Tagged(Box::new(strip_parens(e)), Box::new(t));
                }
                _ => break,
            }
        }
        if in_chain {
            e = Expr::Chain(Box::new(e));
        }
        Ok(e)
    }

    fn new_expression(&mut self) -> Parsed<Expr> {
        self.advance()?;
        if self.eat(P::Dot)? {
            let target = self.identifier_name()?;
            if target.as_str() != "target" {
                return self.unexpected("expected new.target");
            }
            return Ok(Expr::NewTarget);
        }
        // The callee: member accesses only (no calls), or another `new`.
        let mut callee = if self.is_word("new") {
            self.new_expression()?
        } else if self.is_word("import") {
            return self.unexpected("can't use new with import()");
        } else if self.is_word("super") {
            self.advance()?;
            if !self.ctx.super_property || !(self.is(P::Dot) || self.is(P::LBracket)) {
                return self.unexpected("unexpected super");
            }
            Expr::Super
        } else {
            self.primary()?
        };
        loop {
            match &self.tok.tok {
                Tok::Punct(P::Dot) => {
                    self.advance()?;
                    callee = match &self.tok.tok {
                        Tok::Private(name) => {
                            let name = name.clone();
                            self.advance()?;
                            Expr::Member(Box::new(strip_parens(callee)), Member::Private(name), false)
                        }
                        _ => {
                            let name = self.identifier_name()?;
                            Expr::Member(Box::new(strip_parens(callee)), Member::Name(name), false)
                        }
                    };
                }
                Tok::Punct(P::LBracket) => {
                    self.advance()?;
                    let key = self.expression()?;
                    self.expect(P::RBracket)?;
                    callee = Expr::Member(Box::new(strip_parens(callee)), Member::Computed(Box::new(key)), false);
                }
                Tok::Template { .. } => {
                    let t = self.template(true)?;
                    callee = Expr::Tagged(Box::new(strip_parens(callee)), Box::new(t));
                }
                Tok::Punct(P::QuestionDot) => return self.unexpected("can't use new with an optional chain"),
                _ => break,
            }
        }
        let args = if self.is(P::LParen) { self.arguments()? } else { Vec::new() };
        Ok(Expr::New(Box::new(strip_parens(callee)), args))
    }

    fn template(&mut self, tagged: bool) -> Parsed<Template> {
        let mut cooked = Vec::new();
        let mut raw = Vec::new();
        let mut exprs = Vec::new();
        loop {
            let Tok::Template { cooked: c, raw: r, tail } = &self.tok.tok else { return self.unexpected("expected a template") };
            if c.is_none() && !tagged {
                return self.unexpected("bad escape in a template");
            }
            cooked.push(c.clone());
            raw.push(r.clone());
            let tail = *tail;
            if tail {
                self.advance()?;
                break;
            }
            self.advance()?;
            let saved = self.no_in;
            self.no_in = false;
            exprs.push(self.expression()?);
            self.no_in = saved;
            if !self.is(P::RBrace) {
                return self.unexpected("expected '}' in a template");
            }
            self.rescan_template()?;
        }
        Ok(Template { cooked, raw, exprs })
    }

    fn primary(&mut self) -> Parsed<Expr> {
        let token = self.tok.clone();
        match token.tok {
            Tok::Num(n) => {
                if token.octal && self.strict {
                    return self.unexpected("octal literals aren't allowed in strict code");
                }
                self.advance()?;
                Ok(Expr::Num(n))
            }
            Tok::BigInt(digits) => {
                self.advance()?;
                Ok(Expr::BigInt(digits))
            }
            Tok::Str(s) => {
                if token.octal && self.strict {
                    return self.unexpected("octal escapes aren't allowed in strict code");
                }
                self.advance()?;
                Ok(Expr::Str(s))
            }
            Tok::Template { .. } => Ok(Expr::Template(Box::new(self.template(false)?))),
            Tok::Punct(P::Slash) | Tok::Punct(P::SlashAssign) => {
                self.rescan_regex()?;
                let Tok::Regex { pattern, flags } = self.tok.tok.clone() else { unreachable!() };
                let regex = match crate::regex::Regex::new(&pattern, &flags) {
                    Ok(r) => r,
                    Err(e) => {
                        let e = if e.starts_with("Invalid regular expression") { e } else { format!("Invalid regular expression: /{pattern}/{flags}: {e}") };
                        return self.error_at(self.tok.start, &e);
                    }
                };
                self.advance()?;
                Ok(Expr::Regex(Rc::new(regex)))
            }
            Tok::Punct(P::LParen) => self.parenthesized(),
            Tok::Punct(P::LBracket) => self.array_literal(),
            Tok::Punct(P::LBrace) => self.object_literal(),
            Tok::Ident(name) => {
                if !token.escaped {
                    match name.as_str() {
                        "function" => return self.function_expression(false),
                        "async" if self.peek_word(1, "function")? && !self.peek(1)?.nl_before => {
                            self.advance()?;
                            return self.function_expression(true);
                        }
                        "class" => {
                            self.advance()?;
                            return Ok(Expr::Class(self.class(false)?));
                        }
                        "this" => {
                            self.advance()?;
                            return Ok(Expr::This);
                        }
                        "null" => {
                            self.advance()?;
                            return Ok(Expr::Null);
                        }
                        "true" | "false" => {
                            self.advance()?;
                            return Ok(Expr::Bool(name.as_str() == "true"));
                        }
                        "new" => return self.new_expression(),
                        _ => {}
                    }
                }
                if self.is_reserved(&name) && !(token.escaped && !RESERVED.contains(&name.as_str())) {
                    if name.as_str() == "await" && self.ctx.in_class_field {
                        return self.unexpected("await isn't allowed here");
                    }
                    return self.unexpected("expected an expression");
                }
                if self.ctx.in_class_field && name.as_str() == "arguments" {
                    return self.unexpected("arguments isn't allowed in a class field");
                }
                self.advance()?;
                Ok(Expr::Ident(self.ident(name)))
            }
            Tok::Private(_) => self.unexpected("expected an expression"),
            _ => self.unexpected("expected an expression"),
        }
    }

    /// `( ... )`: a parenthesized expression, or an arrow function's
    /// parameters (`(a, b = 1, ...rest)`).
    fn parenthesized(&mut self) -> Parsed<Expr> {
        self.advance()?;
        let saved = self.no_in;
        self.no_in = false;
        let mut list = Vec::new();
        let mut rest = None;
        let mut trailing_comma = false;
        while !self.is(P::RParen) {
            if self.eat(P::Ellipsis)? {
                rest = Some(Box::new(self.binding_target_as_expr()?));
                break;
            }
            list.push(self.assignment()?);
            if !self.is(P::RParen) {
                self.expect(P::Comma)?;
                trailing_comma = self.is(P::RParen);
            }
        }
        self.no_in = saved;
        self.expect(P::RParen)?;
        if rest.is_some() || list.is_empty() || trailing_comma {
            if !self.is(P::Arrow) {
                return self.unexpected("expected '=>'");
            }
            return Ok(Expr::ArrowParams(list, rest));
        }
        let inner = if list.len() == 1 { list.pop().unwrap() } else { Expr::Seq(list) };
        Ok(Expr::Paren(Box::new(inner)))
    }

    /// A rest parameter in `(...)` (a name or pattern), kept as an
    /// expression until `=>` is seen.
    fn binding_target_as_expr(&mut self) -> Parsed<Expr> {
        match &self.tok.tok {
            Tok::Punct(P::LBracket) => self.array_literal(),
            Tok::Punct(P::LBrace) => self.object_literal(),
            _ => Ok(Expr::Ident(self.binding_name()?)),
        }
    }

    fn array_literal(&mut self) -> Parsed<Expr> {
        self.advance()?;
        let saved = self.no_in;
        self.no_in = false;
        let mut items = Vec::new();
        loop {
            if self.eat(P::RBracket)? {
                break;
            }
            if self.eat(P::Comma)? {
                items.push(Item::Hole);
                continue;
            }
            if self.eat(P::Ellipsis)? {
                items.push(Item::Spread(self.assignment()?));
            } else {
                items.push(Item::Expr(self.assignment()?));
            }
            if !self.is(P::RBracket) {
                self.expect(P::Comma)?;
            }
        }
        self.no_in = saved;
        Ok(Expr::Array(items))
    }

    fn property_name(&mut self) -> Parsed<PropName> {
        let token = self.tok.clone();
        let name = match token.tok {
            Tok::Ident(n) => PropName::Name(n),
            Tok::Str(s) => PropName::Name(s),
            Tok::Num(n) => PropName::Num(n),
            Tok::BigInt(digits) => {
                let value = crate::bigint::BigInt::parse(&digits).map(|b| b.to_string_radix(10)).unwrap_or_default();
                PropName::Name(JsStr::from_string(value))
            }
            Tok::Private(n) => PropName::Private(n),
            Tok::Punct(P::LBracket) => {
                self.advance()?;
                let saved = self.no_in;
                self.no_in = false;
                let key = self.assignment()?;
                self.no_in = saved;
                self.expect(P::RBracket)?;
                return Ok(PropName::Computed(Box::new(key)));
            }
            _ => return self.unexpected("expected a property name"),
        };
        self.advance()?;
        Ok(name)
    }

    /// Whether the token after `get`, `set`, `async` or `static` makes it
    /// a modifier (rather than the property's name).
    fn modifier_follows(&mut self) -> Parsed<bool> {
        let t = self.peek(1)?;
        Ok(matches!(t.tok, Tok::Ident(_) | Tok::Str(_) | Tok::Num(_) | Tok::BigInt(_) | Tok::Private(_) | Tok::Punct(P::LBracket) | Tok::Punct(P::Star)))
    }

    fn object_literal(&mut self) -> Parsed<Expr> {
        self.advance()?;
        let saved = self.no_in;
        self.no_in = false;
        let mut props = Vec::new();
        let mut has_proto = false;
        while !self.eat(P::RBrace)? {
            if self.eat(P::Ellipsis)? {
                props.push(Prop::Spread(self.assignment()?));
            } else {
                let prop = self.object_property()?;
                if let Prop::Proto(_) = prop {
                    if has_proto {
                        return self.unexpected("__proto__ given twice");
                    }
                    has_proto = true;
                }
                props.push(prop);
            }
            if !self.is(P::RBrace) {
                self.expect(P::Comma)?;
            }
        }
        self.no_in = saved;
        Ok(Expr::Object(props))
    }

    fn object_property(&mut self) -> Parsed<Prop> {
        let start = self.tok.start;
        let mut is_async = false;
        let mut is_generator = false;
        let mut kind = MethodKind::Method;
        if self.is_word("async") && self.modifier_follows()? && !self.peek(1)?.nl_before {
            self.advance()?;
            is_async = true;
        }
        if self.eat(P::Star)? {
            is_generator = true;
        }
        if !is_async && !is_generator && (self.is_word("get") || self.is_word("set")) && self.modifier_follows()? && !self.peek_is(1, P::Star)? {
            kind = if self.is_word("get") { MethodKind::Getter } else { MethodKind::Setter };
            self.advance()?;
        }
        let shorthand_candidate = matches!(&self.tok.tok, Tok::Ident(_)) && !is_async && !is_generator && kind == MethodKind::Method;
        let ident_token = self.tok.clone();
        let key = self.property_name()?;
        if let PropName::Private(_) = key {
            return self.error_at(start, "private names are only allowed in classes");
        }
        if self.is(P::LParen) || is_async || is_generator || kind != MethodKind::Method {
            let name = method_name(&key, kind);
            let func_kind = match kind {
                MethodKind::Method => FuncKind::Method,
                MethodKind::Getter => FuncKind::Getter,
                MethodKind::Setter => FuncKind::Setter,
            };
            let f = self.function_rest(name, None, func_kind, is_async, is_generator, start, true)?;
            return Ok(Prop::Method(key, f, kind));
        }
        if shorthand_candidate && matches!(self.tok.tok, Tok::Punct(P::Comma | P::RBrace | P::Assign)) {
            let Tok::Ident(name) = ident_token.tok else { unreachable!() };
            // A shorthand must be a name a variable could have.
            let reserved = self.is_reserved(&name) && !(ident_token.escaped && !RESERVED.contains(&name.as_str()));
            if reserved || ident_token.escaped && RESERVED.contains(&name.as_str()) {
                return self.error_at(start, "unexpected reserved word");
            }
            let id = self.ident(name);
            if self.eat(P::Assign)? {
                let default = self.assignment()?;
                return Ok(Prop::CoverInit(id, default));
            }
            return Ok(Prop::Shorthand(id));
        }
        self.expect(P::Colon)?;
        let value = self.assignment_keep_cover()?;
        if let PropName::Name(n) = &key
            && n.as_str() == "__proto__"
            && !matches!(ident_token.tok, Tok::Punct(_))
        {
            return Ok(Prop::Proto(value));
        }
        Ok(Prop::Value(key, value))
    }

    /// An assignment expression inside a literal that may turn out to be a
    /// pattern: `{ a = 1 }` is allowed to reach the outer check.
    fn assignment_keep_cover(&mut self) -> Parsed<Expr> {
        self.assignment()
    }

    // Functions.

    fn function_declaration(&mut self, is_async: bool) -> Parsed<Rc<Function>> {
        let start = if is_async { self.prev_start_of_async() } else { self.tok.start };
        self.expect_word("function")?;
        let is_generator = self.eat(P::Star)?;
        let saved = self.ctx;
        self.ctx.in_generator = is_generator;
        self.ctx.in_async = is_async;
        let name = if self.goal == Goal::Eval && self.at_eof() { None } else { Some(self.binding_name()?) };
        self.ctx = saved;
        let f = self.function_rest(name.as_ref().map(|n| n.name.clone()), None, FuncKind::Normal, is_async, is_generator, start, false)?;
        let mut f = Rc::try_unwrap(f).unwrap();
        // A declaration's name is a variable in the enclosing scope; it's
        // kept in self_name for the resolver to declare there.
        f.self_name = name;
        Ok(Rc::new(f))
    }

    fn prev_start_of_async(&self) -> u32 {
        // `async` was the previous token: the text starts there.
        let before = &self.lex.src[..self.tok.start as usize];
        before.trim_end().strip_suffix("async").map_or(self.tok.start, |s| s.len() as u32)
    }

    fn function_expression(&mut self, is_async: bool) -> Parsed<Expr> {
        let start = if is_async { self.prev_start_of_async() } else { self.tok.start };
        self.expect_word("function")?;
        let is_generator = self.eat(P::Star)?;
        let saved = self.ctx;
        self.ctx.in_generator = is_generator;
        self.ctx.in_async = is_async;
        let name = if self.at_binding_name() { Some(self.binding_name()?) } else { None };
        self.ctx = saved;
        let f = self.function_rest(name.as_ref().map(|n| n.name.clone()), name, FuncKind::Normal, is_async, is_generator, start, false)?;
        Ok(Expr::Function(f))
    }

    /// A function's parameters and body.
    #[allow(clippy::too_many_arguments)]
    fn function_rest(&mut self, name: Option<JsStr>, self_name: Option<Ident>, kind: FuncKind, is_async: bool, is_generator: bool, start: u32, method: bool) -> Parsed<Rc<Function>> {
        let line = self.line();
        let scope = self.new_scope(ScopeKind::Function);
        let saved_ctx = self.ctx;
        let saved_strict = self.strict;
        let saved_no_in = self.no_in;
        let saved_loop = core::mem::replace(&mut self.in_loop_body, false);
        self.no_in = false;
        self.ctx = Context {
            in_function: true,
            in_async: is_async,
            in_generator: is_generator,
            super_property: method || matches!(kind, FuncKind::Constructor { .. }),
            super_call: matches!(kind, FuncKind::Constructor { derived: true }),
            in_class_field: false,
        };
        self.expect(P::LParen)?;
        let mut params = Vec::new();
        let mut rest = None;
        while !self.eat(P::RParen)? {
            if self.eat(P::Ellipsis)? {
                rest = Some(self.binding_target()?);
                self.expect(P::RParen)?;
                break;
            }
            let target = self.binding_target()?;
            let default = if self.eat(P::Assign)? { Some(self.assignment()?) } else { None };
            params.push(Param { target, default });
            if !self.is(P::RParen) {
                self.expect(P::Comma)?;
            }
        }
        if kind == FuncKind::Getter && (!params.is_empty() || rest.is_some()) {
            return self.unexpected("a getter takes no parameters");
        }
        if kind == FuncKind::Setter && (params.len() != 1 || rest.is_some()) {
            return self.unexpected("a setter takes one parameter");
        }
        let simple_params = rest.is_none() && params.iter().all(|p| p.default.is_none() && matches!(p.target, Target::Ident(_)));
        self.expect(P::LBrace)?;
        let mut body = Vec::new();
        let strict = self.directives(&mut body)?;
        if strict && !simple_params {
            return self.unexpected("'use strict' isn't allowed with these parameters");
        }
        while !self.eat(P::RBrace)? {
            if self.at_eof() {
                return self.unexpected("expected '}'");
            }
            body.push(self.statement_item()?);
        }
        let strict = self.strict;
        self.strict = saved_strict;
        self.ctx = saved_ctx;
        self.no_in = saved_no_in;
        self.in_loop_body = saved_loop;
        Ok(Rc::new(Function { name, self_name, params, rest, body, expr_body: None, kind, is_async, is_generator, strict, simple_params, scope, start, end: self.prev_end, line }))
    }

    // Classes.

    fn class(&mut self, declaration: bool) -> Parsed<Rc<Class>> {
        let start = self.prev_end_word_start("class");
        let saved_strict = self.strict;
        self.strict = true;
        let name = if self.at_binding_name() && !self.is_word("extends") {
            Some(self.binding_name()?)
        } else if declaration && self.goal != Goal::Module {
            return self.unexpected("expected the class's name");
        } else {
            None
        };
        let extends = if self.eat_word("extends")? { Some(strip_parens(self.left_hand_side()?)) } else { None };
        let scope = self.new_scope(ScopeKind::Class);
        let instance_scope = self.new_scope(ScopeKind::Function);
        let static_scope = self.new_scope(ScopeKind::Function);
        self.expect(P::LBrace)?;
        let mut constructor = None;
        let mut members = Vec::new();
        let derived = extends.is_some();
        let class_name = name.as_ref().map(|n| n.name.clone());
        while !self.eat(P::RBrace)? {
            if self.eat(P::Semi)? {
                continue;
            }
            let member_start = self.tok.start;
            let mut is_static = false;
            if self.is_word("static") && !self.peek_is(1, P::LParen)? && !self.peek_is(1, P::Assign)? && !self.peek_is(1, P::Semi)? && !self.peek_is(1, P::RBrace)? {
                self.advance()?;
                is_static = true;
                if self.is(P::LBrace) {
                    // static { ... }
                    let saved = self.ctx;
                    self.ctx = Context { in_function: true, in_async: false, in_generator: false, super_property: true, super_call: false, in_class_field: true };
                    let block = self.block()?;
                    self.ctx = saved;
                    members.push(ClassMember::StaticBlock(block.body));
                    continue;
                }
            }
            let mut is_async = false;
            let mut is_generator = false;
            let mut kind = MethodKind::Method;
            if self.is_word("async") && self.modifier_follows()? && !self.peek(1)?.nl_before {
                self.advance()?;
                is_async = true;
            }
            if self.eat(P::Star)? {
                is_generator = true;
            }
            if !is_async && !is_generator && (self.is_word("get") || self.is_word("set")) && self.modifier_follows()? {
                kind = if self.is_word("get") { MethodKind::Getter } else { MethodKind::Setter };
                self.advance()?;
            }
            let key = self.property_name()?;
            if self.is(P::LParen) {
                let is_constructor = !is_static && matches!(&key, PropName::Name(n) if n.as_str() == "constructor");
                if is_constructor {
                    if kind != MethodKind::Method || is_async || is_generator {
                        return self.error_at(member_start, "the constructor can't be a getter, setter, async or generator");
                    }
                    if constructor.is_some() {
                        return self.error_at(member_start, "a class may only have one constructor");
                    }
                    let f = self.function_rest(class_name.clone(), None, FuncKind::Constructor { derived }, false, false, start, true)?;
                    constructor = Some(f);
                    continue;
                }
                let func_kind = match kind {
                    MethodKind::Method => FuncKind::Method,
                    MethodKind::Getter => FuncKind::Getter,
                    MethodKind::Setter => FuncKind::Setter,
                };
                let name = method_name(&key, kind);
                let f = self.function_rest(name, None, func_kind, is_async, is_generator, member_start, true)?;
                members.push(ClassMember::Method { is_static, key, func: f, kind });
                continue;
            }
            if is_async || is_generator || kind != MethodKind::Method {
                return self.unexpected("expected '('");
            }
            if matches!(&key, PropName::Name(n) if n.as_str() == "constructor") || (is_static && matches!(&key, PropName::Name(n) if n.as_str() == "prototype")) {
                return self.error_at(member_start, "invalid field name");
            }
            // A field.
            let value = if self.eat(P::Assign)? {
                let saved = self.ctx;
                self.ctx = Context { in_function: true, in_async: false, in_generator: false, super_property: true, super_call: false, in_class_field: true };
                let e = self.assignment();
                self.ctx = saved;
                Some(e?)
            } else {
                None
            };
            self.semicolon()?;
            members.push(ClassMember::Field { is_static, key, value });
        }
        self.strict = saved_strict;
        let end = self.prev_end;
        let shell = |scope: ScopeId, kind: FuncKind| {
            Rc::new(Function {
                name: None,
                self_name: None,
                params: Vec::new(),
                rest: None,
                body: Vec::new(),
                expr_body: None,
                kind,
                is_async: false,
                is_generator: false,
                strict: true,
                simple_params: true,
                scope,
                start,
                end,
                line: 0,
            })
        };
        Ok(Rc::new(Class {
            name,
            extends,
            constructor,
            members,
            scope,
            instance_init: Some(shell(instance_scope, FuncKind::Fields)),
            static_init: Some(shell(static_scope, FuncKind::StaticBlock)),
            start,
            end,
        }))
    }

    /// Where the keyword just read (`class`) began.
    fn prev_end_word_start(&self, word: &str) -> u32 {
        self.prev_end.saturating_sub(word.len() as u32)
    }

    // Modules.

    fn module_specifier(&mut self) -> Parsed<JsStr> {
        match &self.tok.tok {
            Tok::Str(s) => {
                let s = s.clone();
                self.advance()?;
                // Import attributes (`with { type: 'json' }`) are skipped.
                if (self.is_word("with") || self.is_word("assert")) && !self.tok.nl_before && self.peek_is(1, P::LBrace)? {
                    self.advance()?;
                    self.object_literal()?;
                }
                Ok(s)
            }
            _ => self.unexpected("expected a module name"),
        }
    }

    fn module_export_name(&mut self) -> Parsed<JsStr> {
        match &self.tok.tok {
            Tok::Str(s) => {
                let s = s.clone();
                self.advance()?;
                Ok(s)
            }
            _ => self.identifier_name(),
        }
    }

    fn import_declaration(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        self.advance()?;
        let mut decl = ImportDecl { specifier: JsStr::empty(), default: None, namespace: None, named: Vec::new() };
        if let Tok::Str(_) = self.tok.tok {
            decl.specifier = self.module_specifier()?;
            self.semicolon()?;
            return Ok(Stmt { kind: StmtKind::Import(decl), line });
        }
        if self.at_binding_name() {
            decl.default = Some(self.binding_name()?);
            if !self.eat(P::Comma)? {
                self.expect_word("from")?;
                decl.specifier = self.module_specifier()?;
                self.semicolon()?;
                return Ok(Stmt { kind: StmtKind::Import(decl), line });
            }
        }
        if self.eat(P::Star)? {
            self.expect_word("as")?;
            decl.namespace = Some(self.binding_name()?);
        } else {
            self.expect(P::LBrace)?;
            while !self.eat(P::RBrace)? {
                let imported = self.module_export_name()?;
                let local = if self.eat_word("as")? {
                    self.binding_name()?
                } else {
                    if self.is_reserved(&imported) {
                        return self.unexpected("expected 'as'");
                    }
                    self.ident(imported.clone())
                };
                decl.named.push((imported, local));
                if !self.is(P::RBrace) {
                    self.expect(P::Comma)?;
                }
            }
        }
        self.expect_word("from")?;
        decl.specifier = self.module_specifier()?;
        self.semicolon()?;
        Ok(Stmt { kind: StmtKind::Import(decl), line })
    }

    fn export_declaration(&mut self) -> Parsed<Stmt> {
        let line = self.line();
        self.advance()?;
        let decl = if self.eat(P::Star)? {
            let alias = if self.eat_word("as")? { Some(self.module_export_name()?) } else { None };
            self.expect_word("from")?;
            let specifier = self.module_specifier()?;
            self.semicolon()?;
            ExportDecl::All(specifier, alias)
        } else if self.eat_word("default")? {
            let local = self.ident(JsStr::new("*default*"));
            let stmt_line = self.line();
            let stmt = if self.is_word("function") || (self.is_word("async") && self.peek_word(1, "function")? && !self.peek(1)?.nl_before) {
                let is_async = self.eat_word("async")?;
                let start = self.tok.start;
                self.expect_word("function")?;
                let is_generator = self.eat(P::Star)?;
                let saved = self.ctx;
                self.ctx.in_generator = is_generator;
                self.ctx.in_async = is_async;
                let name = if self.at_binding_name() { Some(self.binding_name()?) } else { None };
                self.ctx = saved;
                let display = Some(name.as_ref().map_or_else(|| JsStr::new("default"), |n| n.name.clone()));
                let f = self.function_rest(display, None, FuncKind::Normal, is_async, is_generator, start, false)?;
                let mut f = Rc::try_unwrap(f).unwrap();
                f.self_name = name;
                Stmt { kind: StmtKind::Function(Rc::new(f)), line: stmt_line }
            } else if self.is_word("class") {
                self.advance()?;
                Stmt { kind: StmtKind::Class(self.class(false)?), line: stmt_line }
            } else {
                let e = self.assignment()?;
                self.semicolon()?;
                Stmt { kind: StmtKind::Expr(e), line: stmt_line }
            };
            ExportDecl::Default(Box::new(stmt), local)
        } else if self.is(P::LBrace) {
            self.advance()?;
            let mut names = Vec::new();
            while !self.eat(P::RBrace)? {
                let local = self.module_export_name()?;
                let exported = if self.eat_word("as")? { self.module_export_name()? } else { local.clone() };
                names.push((local, exported));
                if !self.is(P::RBrace) {
                    self.expect(P::Comma)?;
                }
            }
            let from = if self.eat_word("from")? { Some(self.module_specifier()?) } else { None };
            self.semicolon()?;
            ExportDecl::Named(names, from)
        } else {
            let stmt = self.statement_item()?;
            match &stmt.kind {
                StmtKind::Var(..) | StmtKind::Function(_) | StmtKind::Class(_) => {}
                _ => return self.error_at(self.tok.start, "expected a declaration after export"),
            }
            ExportDecl::Decl(Box::new(stmt))
        };
        Ok(Stmt { kind: StmtKind::Export(decl), line })
    }
}

#[derive(Clone, Copy)]
enum BinOrLogic {
    B(BinOp),
    L(LogicOp),
}

fn strip_parens(e: Expr) -> Expr {
    match e {
        Expr::Paren(inner) => strip_parens(*inner),
        other => other,
    }
}

/// A method's name (`f.name`): its key, with "get "/"set " for accessors.
fn method_name(key: &PropName, kind: MethodKind) -> Option<JsStr> {
    let base = match key {
        PropName::Name(n) => n.clone(),
        PropName::Num(n) => JsStr::from_string(crate::number::to_string(*n)),
        PropName::Private(n) => JsStr::from_string(format!("#{n}")),
        PropName::Computed(_) => return None,
    };
    Some(match kind {
        MethodKind::Method => base,
        MethodKind::Getter => JsStr::from_string(format!("get {base}")),
        MethodKind::Setter => JsStr::from_string(format!("set {base}")),
    })
}

/// The names a pattern declares, in order.
pub fn bound_names<'t>(target: &'t Target, names: &mut Vec<&'t Ident>) {
    match target {
        Target::Ident(id) => names.push(id),
        Target::Member(_) => {}
        Target::Object(props, rest) => {
            for p in props {
                bound_names(&p.value, names);
            }
            if let Some(r) = rest {
                bound_names(r, names);
            }
        }
        Target::Array(items, rest) => {
            for elem in items.iter().flatten() {
                bound_names(&elem.target, names);
            }
            if let Some(r) = rest {
                bound_names(r, names);
            }
        }
    }
}
