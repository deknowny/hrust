//! Recursive-descent parser for the hrust subset.

use crate::ast::*;
use crate::diag::{Diag, Pos};
use crate::lexer::{Tok, Token};
use crate::macros::{group_end, Frag, MacroDef, RECURSION_LIMIT};
use std::rc::Rc;

/// Loads the tokens of module file `name` declared (`mod name;`) in the module
/// at `path` (names from the crate root).
pub type ModLoader<'a> = dyn FnMut(&[String], &str, Pos) -> PResult<Vec<Token>> + 'a;

pub struct Parser<'a> {
    toks: Vec<Token>,
    i: usize,
    next_id: NodeId,
    no_struct: bool,
    hoisted: Vec<Item>,
    /// `macro_rules!` in textual scope (later definitions shadow earlier ones)
    macros: Vec<Rc<MacroDef>>,
    /// set by `#[macro_use]` in the last outer attributes
    macro_use: bool,
    /// expansions so far (fresh names for hygiene)
    fresh: u32,
    load: Option<&'a mut ModLoader<'a>>,
    mod_path: Vec<String>,
    /// syntax errors so far (parsing recovers and goes on, as rustc does)
    errors: Vec<Diag>,
    /// errors of macro expansion; rustc reports them after the syntax errors
    exp_errors: Vec<Diag>,
    /// recover from errors (off when trying a macro fragment)
    recover: bool,
    /// nesting of the syntax tree being built (bounded by [`MAX_NESTING`])
    depth: u32,
}

/// Deepest syntax tree the parser builds: nested expressions, operator and
/// method chains, blocks, types, patterns and items count one level each.
/// The later passes recurse over the tree, so an unbounded tree would
/// overflow the host's stack; deeper programs are rejected with H010.
pub const MAX_NESTING: u32 = 512;

/// Where a macro invocation is expanded.
#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Item,
    Stmt,
    Expr,
}

type PResult<T> = Result<T, Diag>;

/// std macros outside the subset (other unknown names: "cannot find macro").
const STD_MACROS: &[&str] = &[
    "dbg",
    "stringify",
    "concat",
    "include",
    "include_str",
    "include_bytes",
    "env",
    "option_env",
    "cfg",
    "line",
    "column",
    "file",
    "module_path",
    "compile_error",
    "format_args",
    "thread_local",
    "debug_assert_matches",
    "assert_matches",
    "concat_idents",
    "trace_macros",
    "log_syntax",
    "select",
    "join",
    "try",
    "pin",
    "ready",
    "matches_any",
    "const_format_args",
    "is_x86_feature_detected",
];

const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "crate", "else", "enum", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
    "move", "mut", "pub", "ref", "return", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "dyn",
    "async", "await",
];

pub fn parse_program(toks: Vec<Token>) -> PResult<(Program, NodeId)> {
    parse_program_loading(toks, None)
}

/// Parse the main file; `mod name;` files are read through `load` as they are
/// met, so `macro_rules!` scope flows into them (and out with `#[macro_use]`).
pub fn parse_program_loading<'a>(toks: Vec<Token>, load: Option<&'a mut ModLoader<'a>>) -> PResult<(Program, NodeId)> {
    check_delims(&toks)?;
    let mut p = Parser::new(toks, 0);
    p.load = load;
    let (mut items, _) = p.items_body(false)?;
    p.finish()?;
    items.append(&mut p.hoisted);
    Ok((Program { items, files: vec![], sources: vec![], battery_files: vec![], caps: vec![] }, p.next_id))
}

/// Parse the items of a module file; node ids continue from `first_id`.
pub fn parse_items(toks: Vec<Token>, first_id: NodeId) -> PResult<(Vec<Item>, Vec<bool>, NodeId)> {
    check_delims(&toks)?;
    let mut p = Parser::new(toks, first_id);
    let (mut items, mut vis) = p.items_body(false)?;
    p.finish()?;
    for h in p.hoisted.drain(..) {
        items.push(h);
        vis.push(false);
    }
    Ok((items, vis, p.next_id))
}

/// Parse REPL input: either items or statements. Returns (items, stmts-as-block).
pub fn parse_repl(toks: Vec<Token>, first_id: NodeId) -> PResult<(Vec<Item>, Option<Block>, NodeId)> {
    let mut p = Parser::new(toks, first_id);
    p.recover = false;
    if p.looks_like_item() {
        let mut items = Vec::new();
        while !p.at_eof() {
            items.push(p.item()?);
        }
        return Ok((items, None, p.next_id));
    }
    let pos = p.pos();
    let (stmts, tail) = p.block_body(true)?;
    Ok((vec![], Some(Block { stmts, tail, pos }), p.next_id))
}

/// Tokens of `ts` a fragment of kind `f` takes from the start, if it matches.
fn parse_frag(macros: &[Rc<MacroDef>], depth: u32, f: Frag, ts: &[Token]) -> Option<usize> {
    let first = &ts.first()?.tok;
    let lit = |t: &Tok| matches!(t, Tok::Int(..) | Tok::Float(..) | Tok::Str(_) | Tok::Char(_) | Tok::Byte(_));
    match f {
        Frag::Tt => match first {
            Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{") => group_end(ts, 0).map(|e| e + 1),
            Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}") | Tok::Eof => None,
            _ => Some(1),
        },
        Frag::Ident => matches!(first, Tok::Ident(n) if n != "_").then_some(1),
        Frag::Lifetime => matches!(first, Tok::Lifetime(_)).then_some(1),
        Frag::Literal => match first {
            Tok::Punct("-") if matches!(ts.get(1).map(|t| &t.tok), Some(Tok::Int(..) | Tok::Float(..))) => Some(2),
            Tok::Ident(n) if n == "true" || n == "false" => Some(1),
            t if lit(t) => Some(1),
            _ => None,
        },
        Frag::Vis => match first {
            Tok::Ident(n) if n == "pub" => match ts.get(1).map(|t| &t.tok) {
                Some(Tok::Punct("(")) => group_end(ts, 1).map(|e| e + 1),
                _ => Some(1),
            },
            _ => Some(0),
        },
        _ => {
            if f == Frag::Block && *first != Tok::Punct("{") {
                return None;
            }
            let mut toks = ts.to_vec();
            let last = ts.last().unwrap();
            toks.push(Token { tok: Tok::Eof, pos: last.pos, gen: last.gen, orig: last.orig });
            let n = toks.len();
            let mut p = Parser::new(toks, 0);
            p.recover = false;
            p.macros = macros.to_vec();
            p.depth = depth;
            let ok = match f {
                Frag::Expr => p.expr().is_ok(),
                Frag::Ty => p.ty().is_ok(),
                Frag::Pat => p.pattern().is_ok(),
                Frag::PatParam => p.pattern_no_alt().is_ok(),
                Frag::Path => p.path(false).is_ok(),
                Frag::Block => p.block().is_ok(),
                Frag::Item => p.item().is_ok(),
                Frag::Stmt => {
                    if p.is_kw("let") {
                        p.bump();
                        p.pattern().is_ok() && (!p.eat_punct(":") || p.ty().is_ok()) && (!p.eat_punct("=") || p.expr().is_ok())
                    } else if p.looks_like_item() {
                        p.item().is_ok()
                    } else {
                        p.expr().is_ok()
                    }
                }
                _ => false,
            };
            // tokens left in `p` were not taken (expansions inside only grow the taken part)
            ok.then(|| n - (p.toks.len() - p.i))
        }
    }
}

impl<'a> Parser<'a> {
    fn new(toks: Vec<Token>, first_id: NodeId) -> Parser<'a> {
        Parser {
            toks,
            i: 0,
            next_id: first_id,
            no_struct: false,
            hoisted: vec![],
            macros: vec![],
            macro_use: false,
            fresh: 0,
            load: None,
            mod_path: vec![],
            errors: vec![],
            exp_errors: vec![],
            recover: true,
            depth: 0,
        }
    }

    /// Run `f` one nesting level deeper; past [`MAX_NESTING`] the program is
    /// rejected instead of recursing further.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        self.deeper(1)?;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// Add `n` levels (a chain of operators or postfix forms nests its
    /// left-hand side); the caller restores `depth`.
    fn deeper(&mut self, n: u32) -> PResult<()> {
        if self.depth + n > MAX_NESTING {
            return Err(Diag::new("H010", format!("the program nests too deeply (more than {} levels)", MAX_NESTING), self.pos()));
        }
        self.depth += n;
        Ok(())
    }

    /// Record an error and go on; errors met inside a macro expansion are
    /// reported with the expansion errors.
    fn report(&mut self, d: Diag) {
        if self.toks[self.i].gen > 0 {
            self.exp_errors.push(d);
        } else {
            self.errors.push(d);
        }
    }

    /// Every error recorded, syntax errors first (rustc's order).
    fn finish(&mut self) -> PResult<()> {
        let mut all = std::mem::take(&mut self.errors);
        all.append(&mut self.exp_errors);
        match Diag::many(all) {
            Some(d) => Err(d),
            None => Ok(()),
        }
    }

    /// Parse the contents of the delimited group opened at token `open`; on an
    /// error, record it and skip to the closing delimiter (rustc's recovery in
    /// argument, element and field lists). `f` must stop at the closing token.
    fn in_group<T>(&mut self, open: usize, dummy: T, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        match f(self) {
            Ok(v) => Ok(v),
            Err(d) if self.recover => {
                self.report(d);
                if let Some(close) = group_end(&self.toks, open) {
                    self.i = close;
                }
                Ok(dummy)
            }
            Err(d) => Err(d),
        }
    }

    /// Error unless at closing delimiter `close` (not consumed).
    fn at_close(&self, close: &str) -> PResult<()> {
        if self.is_punct(close) {
            Ok(())
        } else {
            self.err(format!("expected `{}`, found {}", close, self.describe()))
        }
    }

    /// rustc's error after an expression that may go on with `.`, `?` or an
    /// operator, or end with one of `ends`.
    fn after_expr_err<T>(&self, ends: &[&str]) -> PResult<T> {
        let mut v: Vec<&str> = ends.iter().copied().chain([".", "?"]).collect();
        v.sort();
        let list: Vec<String> = v.iter().map(|t| format!("`{}`", t)).collect();
        self.err(format!("expected one of {}, or an operator, found {}", list.join(", "), self.describe()))
    }

    /// From token `from`, the index of the `}` that closes the enclosing block
    /// (or of the end of input).
    fn block_end_from(&self, from: usize) -> usize {
        let mut k = from;
        loop {
            match &self.toks[k].tok {
                Tok::Eof => return k,
                t if is_close_tok(t) => return k,
                t if is_open_tok(t) => match group_end(&self.toks, k) {
                    Some(e) => k = e + 1,
                    None => return self.toks.len() - 1,
                },
                _ => k += 1,
            }
        }
    }

    /// `;` expected after a statement: when the next token starts a new line
    /// (or ends the block), report rustc's "expected `;`" at the end of the
    /// previous token and go on as if it were there.
    fn expect_semi(&mut self, ends: &[&str]) -> PResult<()> {
        if self.eat_punct(";") {
            return Ok(());
        }
        let prev = &self.toks[self.i.saturating_sub(1)];
        let cur = &self.toks[self.i];
        if self.recover && self.i > 0 && prev.gen == 0 && cur.gen == 0 && (cur.orig.line > prev.orig.line || self.is_punct("}")) {
            let at = Pos { col: prev.orig.col + tok_len(&prev.tok), ..prev.orig };
            let d = Diag::new("H001", format!("expected `;`, found {}", self.describe()), at);
            self.errors.push(d);
            return Ok(());
        }
        self.after_expr_err(ends)
    }

    fn id(&mut self) -> NodeId {
        self.next_id += 1;
        self.next_id
    }
    fn peek(&self) -> &Tok {
        &self.toks[self.i].tok
    }
    fn peek_at(&self, k: usize) -> &Tok {
        let j = (self.i + k).min(self.toks.len() - 1);
        &self.toks[j].tok
    }
    fn pos(&self) -> Pos {
        self.toks[self.i].pos
    }
    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.i].clone();
        if self.i < self.toks.len() - 1 {
            self.i += 1;
        }
        t
    }
    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(q) if *q == p)
    }
    fn is_punct_at(&self, k: usize, p: &str) -> bool {
        matches!(self.peek_at(k), Tok::Punct(q) if *q == p)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == k)
    }
    fn is_kw_at(&self, n: usize, k: &str) -> bool {
        matches!(self.peek_at(n), Tok::Ident(s) if s == k)
    }
    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        // where the token is written (inside a macro body: the body)
        Err(Diag::new("H001", msg, self.toks[self.i].orig))
    }
    fn describe(&self) -> String {
        match self.peek() {
            Tok::Ident(s) if KEYWORDS.contains(&s.as_str()) || matches!(s.as_str(), "self" | "Self" | "extern") => {
                format!("keyword `{}`", s)
            }
            Tok::Ident(s) => format!("`{}`", s),
            Tok::Lifetime(s) => format!("`'{}`", s),
            Tok::Int(v, _) => format!("`{}`", v),
            Tok::Float(v, _) => format!("`{}`", v),
            Tok::Str(_) => "string literal".into(),
            Tok::Char(_) | Tok::Byte(_) => "char literal".into(),
            Tok::Punct(p) => format!("`{}`", p),
            Tok::Eof => "end of file".into(),
        }
    }
    fn expect_punct(&mut self, p: &str) -> PResult<Pos> {
        if self.is_punct(p) {
            Ok(self.bump().pos)
        } else {
            self.err(format!("expected `{}`, found {}", p, self.describe()))
        }
    }
    fn expect_kw(&mut self, k: &str) -> PResult<Pos> {
        if self.is_kw(k) {
            Ok(self.bump().pos)
        } else {
            self.err(format!("expected `{}`, found {}", k, self.describe()))
        }
    }
    /// Expect `>`, splitting `>>`, `>=`, `>>=` tokens.
    fn expect_gt(&mut self) -> PResult<()> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Punct(">") => {
                self.bump();
                Ok(())
            }
            Tok::Punct(">>") => {
                self.toks[self.i] = Token { tok: Tok::Punct(">"), pos: Pos { col: pos.col + 1, ..pos }, ..self.toks[self.i].clone() };
                Ok(())
            }
            Tok::Punct(">=") => {
                self.toks[self.i] = Token { tok: Tok::Punct("="), pos: Pos { col: pos.col + 1, ..pos }, ..self.toks[self.i].clone() };
                Ok(())
            }
            Tok::Punct(">>=") => {
                self.toks[self.i] = Token { tok: Tok::Punct(">="), pos: Pos { col: pos.col + 1, ..pos }, ..self.toks[self.i].clone() };
                Ok(())
            }
            _ => self.err(format!("expected `>`, found {}", self.describe())),
        }
    }
    fn ident(&mut self) -> PResult<(String, Pos)> {
        match self.peek().clone() {
            Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()) || s == "self" => {
                let p = self.bump().pos;
                Ok((s, p))
            }
            _ => self.err(format!("expected identifier, found {}", self.describe())),
        }
    }
    fn looks_like_item(&self) -> bool {
        let mut k = 0;
        if self.is_punct("#") {
            return true;
        }
        if self.is_kw("pub") {
            k = 1;
        }
        matches!(self.peek_at(k), Tok::Ident(s) if matches!(s.as_str(), "fn" | "struct" | "enum" | "impl" | "use" | "const" | "trait" | "mod" | "static" | "type"))
    }

    // ---------------------------------------------------------------- items

    fn skip_attrs_inner(&mut self) -> PResult<()> {
        while self.is_punct("#") && self.is_punct_at(1, "!") {
            self.bump();
            self.bump();
            self.skip_delimited()?;
        }
        Ok(())
    }

    fn skip_delimited(&mut self) -> PResult<()> {
        let open = match self.peek() {
            Tok::Punct(p) => *p,
            _ => return self.err("expected delimiter"),
        };
        let close = match open {
            "[" => "]",
            "(" => ")",
            "{" => "}",
            _ => return self.err("expected delimiter"),
        };
        self.bump();
        let mut depth = 1;
        while depth > 0 {
            if self.at_eof() {
                return self.err(format!("unclosed `{}`", open));
            }
            if self.is_punct(open) {
                depth += 1;
            } else if self.is_punct(close) {
                depth -= 1;
            }
            self.bump();
        }
        Ok(())
    }

    /// Parses outer attributes, returns derive list.
    fn attrs(&mut self) -> PResult<Vec<String>> {
        let mut derives = Vec::new();
        while self.is_punct("#") {
            self.bump();
            if self.is_punct("!") {
                self.bump();
            }
            self.expect_punct("[")?;
            let (name, pos) = self.ident()?;
            if name == "derive" {
                self.expect_punct("(")?;
                while !self.is_punct(")") {
                    let mut last = self.ident()?.0;
                    while self.eat_punct("::") {
                        last = self.ident()?.0;
                    }
                    derives.push(last);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct(")")?;
                self.expect_punct("]")?;
            } else if name == "macro_use" {
                self.macro_use = true;
                self.expect_punct("]")?;
            } else if matches!(
                name.as_str(),
                "allow" | "warn" | "deny" | "inline" | "must_use" | "rustfmt" | "doc" | "cfg_attr" | "macro_export"
            ) {
                while !self.is_punct("]") {
                    if self.at_eof() {
                        return self.err("unclosed attribute");
                    }
                    if self.is_punct("(") || self.is_punct("[") || self.is_punct("{") {
                        self.skip_delimited()?;
                    } else {
                        self.bump();
                    }
                }
                self.bump();
            } else {
                return Err(Diag::new("H010", format!("attribute `#[{}]` is not supported in v0", name), pos));
            }
        }
        Ok(derives)
    }

    fn item(&mut self) -> PResult<Item> {
        Ok(self.item_vis()?.0)
    }

    /// Items up to `}` (with `braces`) or the end of input; macro definitions
    /// and item-position invocations are handled here.
    fn items_body(&mut self, braces: bool) -> PResult<(Vec<Item>, Vec<bool>)> {
        let mut items = Vec::new();
        let mut vis = Vec::new();
        loop {
            self.skip_attrs_inner()?;
            if braces && self.is_punct("}") {
                break;
            }
            if self.at_eof() {
                if braces {
                    return self.err("unclosed module");
                }
                break;
            }
            if self.macro_here(Ctx::Item)? {
                continue;
            }
            let start = self.i;
            match self.item_vis() {
                Ok((it, v)) => {
                    items.push(it);
                    vis.push(v);
                }
                Err(d) if self.recover => {
                    // rustc goes on with the next item
                    self.report(d);
                    self.skip_item(start);
                }
                Err(d) => return Err(d),
            }
        }
        Ok((items, vis))
    }

    /// Skip the item starting at token `start`: up to a `;` or through its
    /// first `{ .. }` group, or to the `}` that closes the enclosing module.
    fn skip_item(&mut self, start: usize) {
        let mut k = start;
        loop {
            match &self.toks[k].tok {
                Tok::Eof => break,
                Tok::Punct(";") => {
                    k += 1;
                    break;
                }
                Tok::Punct("{") => {
                    k = group_end(&self.toks, k).map(|e| e + 1).unwrap_or(self.toks.len() - 1);
                    break;
                }
                t if is_close_tok(t) => break,
                t if is_open_tok(t) => k = group_end(&self.toks, k).map(|e| e + 1).unwrap_or(self.toks.len() - 1),
                _ => k += 1,
            }
        }
        self.i = k.max(start + 1).min(self.toks.len() - 1);
    }

    // ---------------------------------------------------------------- macro_rules!

    fn find_macro(&self, name: &str) -> Option<Rc<MacroDef>> {
        self.macros.iter().rev().find(|m| m.name == name).cloned()
    }

    /// Index after the outer attributes `#[..]` starting at the current token.
    fn after_attrs(&self) -> usize {
        let mut k = self.i;
        while matches!(self.toks[k].tok, Tok::Punct("#")) && matches!(self.toks.get(k + 1).map(|t| &t.tok), Some(Tok::Punct("["))) {
            match group_end(&self.toks, k + 1) {
                Some(e) => k = e + 1,
                None => break,
            }
        }
        k
    }

    /// A `macro_rules!` definition or an invocation of a user macro in item or
    /// statement position: define / expand it and return true.
    fn macro_here(&mut self, ctx: Ctx) -> PResult<bool> {
        let k = self.after_attrs();
        if !matches!(self.toks.get(k + 1).map(|t| &t.tok), Some(Tok::Punct("!"))) {
            return Ok(false);
        }
        let name = match &self.toks[k].tok {
            Tok::Ident(n) => n.clone(),
            _ => return Ok(false),
        };
        if name == "macro_rules" {
            if k > self.i {
                self.attrs()?;
            }
            self.define_macro()?;
            return Ok(true);
        }
        if self.find_macro(&name).is_none() {
            return Ok(false);
        }
        if ctx == Ctx::Stmt {
            // `m!(..)` followed by an operator is an expression statement
            let open = &self.toks[k + 2].tok;
            if *open != Tok::Punct("{") {
                let after = group_end(&self.toks, k + 2).map(|e| e + 1).unwrap_or(k + 2);
                if !matches!(self.toks.get(after).map(|t| &t.tok), Some(Tok::Punct(";")) | Some(Tok::Punct("}")) | Some(Tok::Eof)) {
                    return Ok(false);
                }
            }
        }
        if k > self.i {
            self.attrs()?;
        }
        self.expand_at(ctx)?;
        Ok(true)
    }

    fn define_macro(&mut self) -> PResult<()> {
        self.bump(); // macro_rules
        self.bump(); // !
        let (name, _) = self.ident()?;
        let open = self.i;
        let close = match (&self.toks[open].tok, group_end(&self.toks, open)) {
            (Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{"), Some(e)) => e,
            _ => return self.err("expected `{` after the macro name"),
        };
        let braces = self.toks[open].tok == Tok::Punct("{");
        let body: Vec<Token> = self.toks[open + 1..close].to_vec();
        let end = self.toks[close].clone();
        self.i = close + 1;
        if !braces {
            self.expect_punct(";")?;
        }
        match MacroDef::parse(name.clone(), &body, &end) {
            Ok(def) => self.macros.push(Rc::new(def)),
            Err(d) if self.recover => {
                self.exp_errors.push(d);
                self.macros.push(Rc::new(MacroDef::broken(name)));
            }
            Err(d) => return Err(d),
        }
        Ok(())
    }

    /// Expand the user macro invoked at the current token, splicing the result
    /// into the token stream (wrapped in parentheses in expression position).
    fn expand_at(&mut self, ctx: Ctx) -> PResult<()> {
        let start = self.i;
        let name_tok = self.toks[start].clone();
        let name = match &name_tok.tok {
            Tok::Ident(n) => n.clone(),
            _ => return self.err("expected a macro name"),
        };
        let def = self.find_macro(&name).unwrap();
        let open = start + 2;
        let close = match (&self.toks[open].tok, group_end(&self.toks, open)) {
            (Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{"), Some(e)) => e,
            _ => {
                self.i = open;
                return self.err("expected one of `(`, `[`, or `{` after the macro name");
            }
        };
        let args: Vec<Token> = self.toks[open + 1..close].to_vec();
        let close_tok = self.toks[close].clone();
        self.fresh += 1;
        let fresh = self.fresh;
        let macros = self.macros.clone();
        let depth = self.depth;
        let mut parse = |f: Frag, ts: &[Token]| parse_frag(&macros, depth, f, ts);
        let r = if name_tok.gen >= RECURSION_LIMIT {
            Err(Diag::new("H001", format!("recursion limit reached while expanding `{}!`", name), name_tok.orig))
        } else {
            def.expand(&args, &close_tok, name_tok.pos.runtime(), name_tok.gen, fresh, &mut parse)
        };
        let mut exp = match r {
            Ok(v) => v,
            // the invocation expands to nothing; the error is reported after the syntax errors
            Err(mut d) if self.recover => {
                if args.is_empty() && d.msg == "unexpected end of macro invocation" {
                    // rustc: at the invocation when it has no tokens
                    d.pos = name_tok.orig;
                }
                self.exp_errors.push(d);
                vec![]
            }
            Err(d) => return Err(d),
        };
        let mut end = close + 1;
        match ctx {
            Ctx::Item => {
                if self.toks[open].tok != Tok::Punct("{") && self.toks[end].tok == Tok::Punct(";") {
                    end += 1;
                }
            }
            Ctx::Stmt => {}
            Ctx::Expr => {
                let g = name_tok.gen + 1;
                exp.insert(0, Token { tok: Tok::Punct("("), pos: name_tok.pos, gen: g, orig: name_tok.orig });
                exp.push(Token { tok: Tok::Punct(")"), pos: name_tok.pos, gen: g, orig: close_tok.orig });
            }
        }
        self.toks.splice(start..end, exp);
        self.i = start;
        Ok(())
    }

    /// An item and whether it is `pub` (any `pub(..)` counts as visible in the crate).
    fn item_vis(&mut self) -> PResult<(Item, bool)> {
        self.nested(|p| p.item_vis_nested())
    }

    fn item_vis_nested(&mut self) -> PResult<(Item, bool)> {
        let derives = self.attrs()?;
        let is_pub = self.eat_kw("pub");
        if is_pub && self.is_punct("(") {
            // pub(crate), pub(super), pub(in path)
            self.skip_delimited()?;
        }
        let pos = self.pos();
        if self.is_kw("mod") {
            let macro_use = std::mem::take(&mut self.macro_use);
            self.bump();
            let (name, npos) = self.ident()?;
            let file_mod = self.is_punct(";");
            if file_mod && self.load.is_none() {
                self.bump();
                return Ok((Item::Mod(ModDecl { name, pos: npos, items: None, vis: vec![], file: pos.file, ext: false }), is_pub));
            }
            let scope = self.macros.len();
            let saved = std::mem::take(&mut self.hoisted);
            self.mod_path.push(name.clone());
            let (mut items, mut vis) = if file_mod {
                self.bump();
                let load = self.load.as_mut().unwrap();
                let toks = load(&self.mod_path[..self.mod_path.len() - 1], &name, npos)?;
                let outer = (std::mem::replace(&mut self.toks, toks), self.i);
                self.i = 0;
                let r = self.items_body(false);
                self.toks = outer.0;
                self.i = outer.1;
                r?
            } else {
                self.expect_punct("{")?;
                let r = self.items_body(true)?;
                self.expect_punct("}")?;
                r
            };
            self.mod_path.pop();
            if !macro_use {
                self.macros.truncate(scope);
            }
            for h in std::mem::replace(&mut self.hoisted, saved) {
                items.push(h);
                vis.push(false);
            }
            return Ok((Item::Mod(ModDecl { name, pos: npos, items: Some(items), vis, file: pos.file, ext: false }), is_pub));
        }
        if self.is_kw("use") {
            let mut it = self.use_decl()?;
            if let Item::Use(u) = &mut it {
                u.is_pub = is_pub;
            }
            return Ok((it, is_pub));
        }
        let it = self.item_inner(derives, pos)?;
        Ok((it, is_pub))
    }

    fn item_inner(&mut self, derives: Vec<String>, pos: Pos) -> PResult<Item> {
        match self.peek().clone() {
            Tok::Ident(k) => match k.as_str() {
                "fn" => Ok(Item::Fn(self.fn_decl(false)?)),
                "struct" => self.struct_decl(derives),
                "enum" => self.enum_decl(derives),
                "impl" => self.impl_decl(),
                "const" => Ok(Item::Const(self.const_decl()?)),
                "use" => self.use_decl(),
                "trait" => self.trait_decl(),
                "static" => Err(Diag::new("H010", "`static` items are not supported in v0 (use `const`)", pos)),
                "type" => {
                    self.expect_kw("type")?;
                    let (name, npos) = self.ident()?;
                    let generics = if self.is_punct("<") { self.generic_params()?.into_iter().map(|g| g.name).collect() } else { vec![] };
                    self.expect_punct("=")?;
                    let ty = self.ty()?;
                    self.expect_punct(";")?;
                    Ok(Item::TypeAlias(TypeAliasDecl { name, pos: npos, generics, ty }))
                }
                "unsafe" => Err(Diag::new("H010", "`unsafe` is not supported in hrust", pos)),
                "macro_rules" => Err(Diag::new("H010", "`macro_rules!` is not supported in v0", pos)),
                "async" => Err(Diag::new("H010", "`async` is not supported in v0", pos)),
                "extern" => Err(Diag::new("H010", "`extern` is not supported in hrust", pos)),
                _ => self.err(format!("expected item, found {}", self.describe())),
            },
            _ => self.err(format!("expected item, found {}", self.describe())),
        }
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        self.expect_kw("const")?;
        let (name, pos) = self.ident()?;
        self.expect_punct(":")?;
        let ty = self.ty()?;
        self.expect_punct("=")?;
        let value = self.expr()?;
        self.expect_punct(";")?;
        Ok(ConstDecl { name, pos, ty, value })
    }

    fn use_decl(&mut self) -> PResult<Item> {
        let pos = self.expect_kw("use")?;
        let mut entries = Vec::new();
        self.use_tree(Vec::new(), &mut entries)?;
        self.expect_punct(";")?;
        Ok(Item::Use(UseDecl { pos, is_pub: false, entries }))
    }

    fn use_tree(&mut self, prefix: Vec<String>, out: &mut Vec<(Vec<String>, Option<String>, Pos)>) -> PResult<()> {
        let mut path = prefix;
        let pos = self.pos();
        loop {
            if self.is_punct("{") {
                self.bump();
                while !self.is_punct("}") {
                    self.use_tree(path.clone(), out)?;
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("}")?;
                return Ok(());
            }
            if self.eat_punct("*") {
                out.push((path, None, pos));
                return Ok(());
            }
            let name = match self.peek().clone() {
                Tok::Ident(s) if s == "crate" || s == "super" || s == "self" => {
                    self.bump();
                    s
                }
                _ => self.ident()?.0,
            };
            path.push(name);
            if !self.eat_punct("::") {
                break;
            }
        }
        let mut alias = path.last().cloned().unwrap_or_default();
        if self.eat_kw("as") {
            alias = self.ident()?.0;
        }
        if alias == "self" && path.len() >= 2 {
            path.pop();
            alias = path.last().cloned().unwrap_or_default();
        }
        out.push((path, Some(alias), pos));
        Ok(())
    }

    fn fields(&mut self) -> PResult<Fields> {
        if self.is_punct("{") {
            self.bump();
            let open = self.i - 1;
            let fs = self.in_group(open, vec![], |s| {
                let mut fs = Vec::new();
                while !s.is_punct("}") {
                    s.attrs()?;
                    s.eat_kw("pub");
                    let (n, p) = s.ident()?;
                    s.expect_punct(":")?;
                    let t = s.ty()?;
                    fs.push((n, t, p));
                    if !s.eat_punct(",") {
                        break;
                    }
                }
                if !s.is_punct("}") {
                    // rustc: at the end of the field before
                    let prev = &s.toks[s.i - 1];
                    let at = Pos { col: prev.orig.col + tok_len(&prev.tok), ..prev.orig };
                    return Err(Diag::new("H001", format!("expected `,`, or `}}`, found {}", s.describe()), at));
                }
                Ok(fs)
            })?;
            self.expect_punct("}")?;
            Ok(Fields::Named(fs))
        } else if self.is_punct("(") {
            self.bump();
            let open = self.i - 1;
            let ts = self.in_group(open, vec![], |s| {
                let mut ts = Vec::new();
                while !s.is_punct(")") {
                    s.eat_kw("pub");
                    ts.push(s.ty()?);
                    if !s.eat_punct(",") {
                        break;
                    }
                }
                s.at_close(")")?;
                Ok(ts)
            })?;
            self.expect_punct(")")?;
            Ok(Fields::Tuple(ts))
        } else {
            Ok(Fields::Unit)
        }
    }

    /// `<'a, T: Bound + 'a, U>`; lifetimes are accepted and dropped.
    fn generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        let mut out = Vec::new();
        if !self.eat_punct("<") {
            return Ok(out);
        }
        while !self.is_punct(">") {
            if let Tok::Lifetime(_) = self.peek() {
                self.bump();
                if self.eat_punct(":") {
                    while let Tok::Lifetime(_) = self.peek() {
                        self.bump();
                        if !self.eat_punct("+") {
                            break;
                        }
                    }
                }
            } else if self.is_kw("const") {
                return Err(Diag::new("H010", "const generics are not supported in v0", self.pos()));
            } else {
                let (name, pos) = self.ident()?;
                let bounds = if self.eat_punct(":") { self.bound_list()? } else { vec![] };
                if self.is_punct("=") {
                    return Err(Diag::new("H010", "default type parameters are not supported in v0", self.pos()));
                }
                out.push(GenericParam { name, bounds, pos });
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_gt()?;
        Ok(out)
    }

    /// `Trait + Trait<X> + Fn(A) -> B + 'a + ?Sized`; lifetimes and `?Sized` are dropped.
    fn bound_list(&mut self) -> PResult<Vec<TypeExpr>> {
        let mut out = Vec::new();
        loop {
            if let Tok::Lifetime(_) = self.peek() {
                self.bump();
            } else if self.eat_punct("?") {
                self.path(false)?;
            } else if self.is_punct("(") {
                self.bump();
                out.extend(self.bound_list()?);
                self.expect_punct(")")?;
            } else {
                out.push(self.ty_path_or_fn()?);
            }
            if !self.eat_punct("+") {
                break;
            }
        }
        Ok(out)
    }

    /// `where T: A + B, 'a: 'b` — bounds are added to the generic parameters.
    fn where_clause(&mut self, generics: &mut [GenericParam], self_bounds: Option<&mut Vec<TypeExpr>>) -> PResult<()> {
        if !self.eat_kw("where") {
            return Ok(());
        }
        let mut self_bounds = self_bounds;
        while !self.is_punct("{") && !self.is_punct(";") && !self.at_eof() {
            if let Tok::Lifetime(_) = self.peek() {
                self.bump();
                self.expect_punct(":")?;
                self.bound_list()?;
            } else {
                let pos = self.pos();
                let t = self.ty()?;
                self.expect_punct(":")?;
                let b = self.bound_list()?;
                let name = match &t {
                    TypeExpr::Path(p) if p.segs.len() == 1 && p.segs[0].generics.is_empty() => p.segs[0].name.clone(),
                    _ => String::new(),
                };
                if let Some(g) = generics.iter_mut().find(|g| g.name == name) {
                    g.bounds.extend(b);
                } else if let (true, Some(sb)) = (name == "Self", self_bounds.as_mut()) {
                    sb.extend(b);
                } else if name == "Self" {
                    // `where Self: Sized` on trait methods
                } else {
                    return Err(Diag::new("H010", "`where` bounds on types other than generic parameters are not supported in v0", pos));
                }
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        Ok(())
    }

    fn struct_decl(&mut self, derives: Vec<String>) -> PResult<Item> {
        self.expect_kw("struct")?;
        let (name, pos) = self.ident()?;
        let mut generics = self.generic_params()?;
        self.where_clause(&mut generics, None)?;
        let fields = self.fields()?;
        if !matches!(fields, Fields::Named(_)) {
            self.where_clause(&mut generics, None)?;
            self.expect_punct(";")?;
        }
        Ok(Item::Struct(StructDecl { name, pos, fields, derives, generics }))
    }

    fn enum_decl(&mut self, derives: Vec<String>) -> PResult<Item> {
        self.expect_kw("enum")?;
        let (name, pos) = self.ident()?;
        let mut generics = self.generic_params()?;
        self.where_clause(&mut generics, None)?;
        self.expect_punct("{")?;
        let open = self.i - 1;
        let variants = self.in_group(open, vec![], |s| {
            let mut variants = Vec::new();
            while !s.is_punct("}") {
                s.attrs()?;
                let (vn, vp) = s.ident()?;
                let fields = s.fields()?;
                let disc = if s.eat_punct("=") { Some(s.expr()?) } else { None };
                let unit = matches!(fields, Fields::Unit) && disc.is_none();
                variants.push(Variant { name: vn, pos: vp, fields, disc });
                if !s.eat_punct(",") {
                    if !s.is_punct("}") {
                        let want = if unit { "`(`, `,`, `=`, `{`, or `}`" } else { "`,`, `=`, or `}`" };
                        return s.err(format!("expected one of {}, found {}", want, s.describe()));
                    }
                    break;
                }
            }
            Ok(variants)
        })?;
        self.expect_punct("}")?;
        Ok(Item::Enum(EnumDecl { name, pos, variants, derives, generics }))
    }

    fn trait_decl(&mut self) -> PResult<Item> {
        self.expect_kw("trait")?;
        let (name, pos) = self.ident()?;
        let mut generics = self.generic_params()?;
        let mut supertraits = if self.eat_punct(":") { self.bound_list()? } else { vec![] };
        self.where_clause(&mut generics, Some(&mut supertraits))?;
        self.expect_punct("{")?;
        let mut methods = Vec::new();
        let mut assoc_types = Vec::new();
        while !self.is_punct("}") {
            self.attrs()?;
            if self.is_kw("fn") {
                let start = self.i;
                match self.fn_decl_opt(true, true) {
                    Ok(m) => methods.push(m),
                    Err(d) if self.recover => {
                        self.report(d);
                        self.skip_item(start);
                    }
                    Err(d) => return Err(d),
                }
            } else if self.is_kw("type") {
                self.bump();
                let (n, p) = self.ident()?;
                if self.eat_punct(":") {
                    self.bound_list()?;
                }
                if self.is_punct("=") {
                    return Err(Diag::new("H010", "default associated types are not supported", self.pos()));
                }
                self.expect_punct(";")?;
                assoc_types.push((n, p));
            } else if self.is_kw("const") {
                return Err(Diag::new("H010", "associated constants in traits are not supported in v0", self.pos()));
            } else {
                return self.err(format!("expected `fn` or `type` in trait, found {}", self.describe()));
            }
        }
        self.expect_punct("}")?;
        Ok(Item::Trait(TraitDecl { name, pos, generics, supertraits, methods, assoc_types }))
    }

    fn impl_decl(&mut self) -> PResult<Item> {
        let pos = self.expect_kw("impl")?;
        let mut generics = self.generic_params()?;
        if self.is_punct("!") {
            return Err(Diag::new("H010", "negative impls are not supported", self.pos()));
        }
        let first = self.ty()?;
        let (ty, trait_) = if self.eat_kw("for") {
            let t = self.ty()?;
            let tr = match first {
                TypeExpr::Path(p) => p,
                _ => return Err(Diag::new("H001", "expected trait path", pos)),
            };
            (t, Some(tr))
        } else {
            (first, None)
        };
        self.where_clause(&mut generics, None)?;
        self.expect_punct("{")?;
        let mut fns = Vec::new();
        let mut consts = Vec::new();
        let mut assoc_types = Vec::new();
        while !self.is_punct("}") {
            if self.macro_here(Ctx::Item)? {
                continue;
            }
            self.attrs()?;
            self.eat_kw("pub");
            if self.is_punct("(") {
                self.skip_delimited()?;
            }
            if self.is_kw("const") {
                consts.push(self.const_decl()?);
            } else if self.is_kw("fn") {
                let start = self.i;
                match self.fn_decl(true) {
                    Ok(f) => fns.push(f),
                    Err(d) if self.recover => {
                        self.report(d);
                        self.skip_item(start);
                    }
                    Err(d) => return Err(d),
                }
            } else if self.is_kw("type") {
                self.bump();
                let (n, p) = self.ident()?;
                self.expect_punct("=")?;
                let t = self.ty()?;
                self.expect_punct(";")?;
                assoc_types.push((n, t, p));
            } else {
                return self.err(format!("expected `fn` or `const` in impl, found {}", self.describe()));
            }
        }
        self.expect_punct("}")?;
        Ok(Item::Impl(ImplDecl { pos, ty, trait_, fns, consts, generics, assoc_types }))
    }

    fn fn_decl(&mut self, in_impl: bool) -> PResult<FnDecl> {
        Ok(self.fn_decl_opt(in_impl, false)?.0)
    }

    /// Function item; with `decl_ok`, `fn f(..);` without a body is accepted (trait methods).
    fn fn_decl_opt(&mut self, in_impl: bool, decl_ok: bool) -> PResult<(FnDecl, bool)> {
        self.expect_kw("fn")?;
        let (name, pos) = self.ident()?;
        let mut generics = self.generic_params()?;
        self.expect_punct("(")?;
        let open = self.i - 1;
        let mut self_param = None;
        let mut params = Vec::new();
        // self parameter
        if in_impl {
            let save = self.i;
            if self.is_punct("&") {
                self.bump();
                if let Tok::Lifetime(_) = self.peek() {
                    self.bump();
                }
                let m = self.eat_kw("mut");
                if self.eat_kw("self") {
                    self_param = Some((if m { SelfKind::RefMut } else { SelfKind::Ref }, false));
                } else {
                    self.i = save;
                }
            } else if self.is_kw("mut") && self.is_kw_at(1, "self") {
                self.bump();
                self.bump();
                self_param = Some((SelfKind::Value, true));
            } else if self.is_kw("self") {
                self.bump();
                self_param = Some((SelfKind::Value, false));
            }
            if self_param.is_some() {
                if self.eat_punct(":") {
                    return Err(Diag::new("H010", "typed `self` parameters are not supported in v0", self.pos()));
                }
                if !self.eat_punct(",") && !self.is_punct(")") {
                    return self.err("expected `,` or `)`");
                }
            }
        }
        let mut params = self.in_group(open, vec![], |s| {
            while !s.is_punct(")") {
                let pat = s.pattern_no_alt()?;
                if !s.eat_punct(":") {
                    return s.err(format!("expected one of `:`, `@`, or `|`, found {}", s.describe()));
                }
                let ty = s.ty()?;
                params.push(Param { pat, ty });
                if !s.eat_punct(",") {
                    break;
                }
            }
            s.at_close(")")?;
            Ok(params)
        })?;
        self.expect_punct(")")?;
        let ret = if self.eat_punct("->") { Some(self.ty()?) } else { None };
        self.where_clause(&mut generics, None)?;
        // `impl Trait` in argument position: an anonymous generic parameter
        for p in params.iter_mut() {
            desugar_impl_arg(&mut p.ty, &mut generics);
        }
        if decl_ok && self.eat_punct(";") {
            let body = Block { stmts: vec![], tail: None, pos };
            return Ok((FnDecl { name, pos, self_param, params, ret, body, generics }, false));
        }
        let body = self.block()?;
        Ok((FnDecl { name, pos, self_param, params, ret, body, generics }, true))
    }

    // ---------------------------------------------------------------- types

    pub fn ty(&mut self) -> PResult<TypeExpr> {
        self.nested(|p| p.ty_nested())
    }

    fn ty_nested(&mut self) -> PResult<TypeExpr> {
        let pos = self.pos();
        if self.eat_punct("&") {
            let mut lt = None;
            if let Tok::Lifetime(l) = self.peek().clone() {
                self.bump();
                lt = Some(l);
            }
            let m = self.eat_kw("mut");
            let inner = self.ty()?;
            return Ok(TypeExpr::Ref(m, Box::new(inner), pos, lt));
        }
        if self.is_punct("&&") {
            // split
            self.toks[self.i] = Token { tok: Tok::Punct("&"), pos: Pos { col: pos.col + 1, ..pos }, ..self.toks[self.i].clone() };
            let inner = self.ty()?;
            return Ok(TypeExpr::Ref(false, Box::new(inner), pos, None));
        }
        if self.eat_punct("(") {
            let mut ts = Vec::new();
            let mut trailing = false;
            while !self.is_punct(")") {
                ts.push(self.ty()?);
                trailing = false;
                if !self.eat_punct(",") {
                    break;
                }
                trailing = true;
            }
            self.expect_punct(")")?;
            if ts.len() == 1 && !trailing {
                return Ok(ts.pop().unwrap());
            }
            return Ok(TypeExpr::Tuple(ts, pos));
        }
        if self.eat_punct("[") {
            let el = self.ty()?;
            if self.eat_punct(";") {
                let n = self.expr()?;
                self.expect_punct("]")?;
                return Ok(TypeExpr::Array(Box::new(el), Box::new(n), pos));
            }
            self.expect_punct("]")?;
            return Ok(TypeExpr::Slice(Box::new(el), pos));
        }
        if self.eat_punct("!") {
            return Ok(TypeExpr::Never(pos));
        }
        if self.is_kw("_") {
            self.bump();
            return Ok(TypeExpr::Infer(pos));
        }
        if self.is_kw("impl") || self.is_kw("dyn") {
            let is_dyn = self.is_kw("dyn");
            self.bump();
            let bounds: Vec<TypeExpr> = self
                .bound_list()?
                .into_iter()
                .filter(|b| !matches!(b, TypeExpr::Path(pp) if matches!(pp.last(), "Send" | "Sync" | "Unpin")))
                .collect();
            if let Some(TypeExpr::Fn(a, b, _)) = bounds.iter().find(|b| matches!(b, TypeExpr::Fn(..))).cloned() {
                return Ok(TypeExpr::Fn(a, b, pos));
            }
            if bounds.is_empty() {
                return Err(Diag::new("H010", "`impl/dyn` needs a trait", pos));
            }
            return Ok(if is_dyn { TypeExpr::Dyn(bounds, pos) } else { TypeExpr::Impl(bounds, pos) });
        }
        if self.is_kw("fn") {
            self.bump();
            return self.fn_type_rest(pos);
        }
        if self.is_punct("<") {
            return Ok(TypeExpr::Path(self.qualified_path()?));
        }
        self.ty_path_or_fn()
    }

    fn fn_type_rest(&mut self, pos: Pos) -> PResult<TypeExpr> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        while !self.is_punct(")") {
            args.push(self.ty()?);
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(")")?;
        let ret = if self.eat_punct("->") { Some(Box::new(self.ty()?)) } else { None };
        Ok(TypeExpr::Fn(args, ret, pos))
    }

    fn ty_path_or_fn(&mut self) -> PResult<TypeExpr> {
        let pos = self.pos();
        if matches!(self.peek(), Tok::Ident(s) if s == "Fn" || s == "FnMut" || s == "FnOnce") && self.is_punct_at(1, "(") {
            self.bump();
            return self.fn_type_rest(pos);
        }
        let path = self.path(false)?;
        Ok(TypeExpr::Path(path))
    }

    /// `<T as Trait>::name` / `<T>::name`: resolved as `T::name` (the trait only
    /// disambiguates in rustc; method lookup on `T` finds the same item here).
    fn qualified_path(&mut self) -> PResult<Path> {
        let pos = self.expect_punct("<")?;
        let t = self.ty()?;
        if self.eat_kw("as") {
            self.ty_path_or_fn()?;
        }
        self.expect_gt()?;
        self.expect_punct("::")?;
        let rest = self.path(true)?;
        let mut segs = match t {
            TypeExpr::Path(p) => p.segs,
            other => return Err(Diag::new("H010", "qualified paths are supported for named types in v0", other.pos())),
        };
        segs.extend(rest.segs);
        Ok(Path { segs, pos })
    }

    /// Path; in expression context generics need `::<`.
    fn path(&mut self, expr_ctx: bool) -> PResult<Path> {
        let pos = self.pos();
        let mut segs = Vec::new();
        if self.is_punct("::") {
            self.bump();
        }
        loop {
            let (name, p) = match self.peek().clone() {
                Tok::Ident(s) if s == "self" || s == "Self" || s == "crate" || s == "super" || !KEYWORDS.contains(&s.as_str()) => {
                    let p = self.bump().pos;
                    (s, p)
                }
                _ => return self.err(format!("expected identifier, found {}", self.describe())),
            };
            let mut generics = Vec::new();
            let mut assoc = Vec::new();
            let mut lifetimes = Vec::new();
            let has_generics = if expr_ctx {
                self.is_punct("::") && self.is_punct_at(1, "<")
            } else {
                self.is_punct("<") || (self.is_punct("::") && self.is_punct_at(1, "<"))
            };
            if has_generics {
                if self.is_punct("::") {
                    self.bump();
                }
                self.expect_punct("<")?;
                while !self.is_punct(">") && !self.is_punct(">>") && !self.is_punct(">=") && !self.is_punct(">>=") {
                    if let Tok::Lifetime(l) = self.peek().clone() {
                        self.bump();
                        lifetimes.push(l);
                    } else if matches!(self.peek(), Tok::Ident(_)) && self.is_punct_at(1, "=") {
                        let (an, _) = self.ident()?;
                        self.bump();
                        let t = self.ty()?;
                        assoc.push((an, t));
                    } else {
                        generics.push(self.ty()?);
                    }
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_gt()?;
            }
            segs.push(PathSeg { name, generics, assoc, lifetimes, pos: p });
            if self.is_punct("::") && matches!(self.peek_at(1), Tok::Ident(_)) {
                self.bump();
                continue;
            }
            break;
        }
        Ok(Path { segs, pos })
    }

    // ---------------------------------------------------------------- blocks & statements

    fn block(&mut self) -> PResult<Block> {
        self.nested(|p| p.block_nested())
    }

    fn block_nested(&mut self) -> PResult<Block> {
        let pos = self.expect_punct("{")?;
        let (stmts, tail) = self.block_body(false)?;
        self.expect_punct("}")?;
        Ok(Block { stmts, tail, pos })
    }

    fn block_body(&mut self, top: bool) -> PResult<(Vec<Stmt>, Option<Box<Expr>>)> {
        let scope = self.macros.len();
        let r = self.block_body_inner(top);
        self.macros.truncate(scope);
        r
    }

    fn block_body_inner(&mut self, top: bool) -> PResult<(Vec<Stmt>, Option<Box<Expr>>)> {
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            if top && self.at_eof() {
                break;
            }
            if !top && self.is_punct("}") {
                break;
            }
            if self.eat_punct(";") {
                continue;
            }
            let start = self.i;
            match self.stmt(top, &mut stmts, &mut tail) {
                Ok(true) => break,
                Ok(false) => {}
                Err(d) if self.recover => {
                    // rustc skips the rest of the block
                    self.report(d);
                    self.i = self.block_end_from(start);
                    break;
                }
                Err(d) => return Err(d),
            }
        }
        Ok((stmts, tail))
    }

    /// One statement (or the tail expression); true at the end of the block.
    fn stmt(&mut self, top: bool, stmts: &mut Vec<Stmt>, tail: &mut Option<Box<Expr>>) -> PResult<bool> {
        {
            if self.macro_here(Ctx::Stmt)? {
                return Ok(false);
            }
            if self.looks_like_item() && !(self.is_kw("use")) {
                if self.is_punct("#") {
                    // attributes on statements (e.g. #[allow]) — skip
                    self.attrs()?;
                    return Ok(false);
                }
                if self.is_kw("fn") {
                    // nested fn items are hoisted to the top level
                    let f = self.fn_decl(false)?;
                    self.hoisted.push(Item::Fn(f));
                    return Ok(false);
                }
                return Err(Diag::new("H010", "items inside function bodies are not supported in v0", self.pos()));
            }
            if self.is_kw("use") {
                return Err(Diag::new("H010", "`use` inside function bodies is not supported in v0; put it at the top level", self.pos()));
            }
            if self.is_kw("let") {
                let pos = self.bump().pos;
                let pat = self.pattern()?;
                let ty = if self.eat_punct(":") { Some(self.ty()?) } else { None };
                let init = if self.eat_punct("=") { Some(self.expr()?) } else { None };
                let els = if self.eat_kw("else") { Some(self.block()?) } else { None };
                if init.is_some() && els.is_none() {
                    self.expect_semi(&[";", "else"])?;
                } else {
                    self.expect_punct(";")?;
                }
                stmts.push(Stmt::Let { pat, ty, init, els, pos });
                return Ok(false);
            }
            let block_like = self.starts_block_like();
            let e = if block_like { self.block_like_stmt_expr()? } else { self.expr()? };
            if self.eat_punct(";") {
                stmts.push(Stmt::Expr(e, true));
                return Ok(false);
            }
            let at_end = if top { self.at_eof() } else { self.is_punct("}") };
            if at_end {
                *tail = Some(Box::new(e));
                return Ok(true);
            }
            if block_like {
                stmts.push(Stmt::Expr(e, false));
                return Ok(false);
            }
            self.expect_semi(&[";", "}"])?;
            stmts.push(Stmt::Expr(e, true));
            Ok(false)
        }
    }

    fn starts_block_like(&self) -> bool {
        match self.peek() {
            Tok::Ident(s) => matches!(s.as_str(), "if" | "match" | "loop" | "while" | "for" | "unsafe"),
            Tok::Punct("{") => true,
            Tok::Lifetime(_) => self.is_punct_at(1, ":"),
            _ => false,
        }
    }

    fn block_like_stmt_expr(&mut self) -> PResult<Expr> {
        let e = self.primary()?;
        // allow method-call chains after block-like expressions e.g. `match x {..}.len()` is rare; keep Rust semantics
        if self.is_punct(".") || self.is_punct("?") {
            let e = self.postfix(e)?;
            return self.binary_rest(e, 1);
        }
        Ok(e)
    }

    // ---------------------------------------------------------------- expressions

    pub fn expr(&mut self) -> PResult<Expr> {
        self.expr_ns(false)
    }

    fn mk(&mut self, pos: Pos, kind: ExprKind) -> Expr {
        Expr { id: self.id(), pos, kind }
    }

    fn expr_ns(&mut self, no_struct: bool) -> PResult<Expr> {
        let save = self.no_struct;
        self.no_struct = no_struct;
        let r = self.assign_expr();
        self.no_struct = save;
        r
    }

    fn assign_expr(&mut self) -> PResult<Expr> {
        self.nested(|p| p.assign_expr_nested())
    }

    fn assign_expr_nested(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        // prefix-only forms
        if self.is_kw("return") {
            self.bump();
            let v = if self.expr_ends() { None } else { Some(Box::new(self.assign_expr()?)) };
            return Ok(self.mk(pos, ExprKind::Return(v)));
        }
        if self.is_kw("break") {
            self.bump();
            let label = if let Tok::Lifetime(l) = self.peek().clone() {
                self.bump();
                Some(l)
            } else {
                None
            };
            let v = if self.expr_ends() { None } else { Some(Box::new(self.assign_expr()?)) };
            return Ok(self.mk(pos, ExprKind::Break(label, v)));
        }
        if self.is_kw("continue") {
            self.bump();
            let label = if let Tok::Lifetime(l) = self.peek().clone() {
                self.bump();
                Some(l)
            } else {
                None
            };
            return Ok(self.mk(pos, ExprKind::Continue(label)));
        }
        if self.is_punct("|") || self.is_punct("||") || (self.is_kw("move") && (self.is_punct_at(1, "|") || self.is_punct_at(1, "||"))) {
            return self.closure();
        }
        let lhs = self.range_expr()?;
        if self.is_punct("=") {
            self.bump();
            let rhs = self.assign_expr()?;
            return Ok(self.mk(lhs.pos, ExprKind::Assign(Box::new(lhs), Box::new(rhs))));
        }
        let op = match self.peek() {
            Tok::Punct("+=") => Some(BinOp::Add),
            Tok::Punct("-=") => Some(BinOp::Sub),
            Tok::Punct("*=") => Some(BinOp::Mul),
            Tok::Punct("/=") => Some(BinOp::Div),
            Tok::Punct("%=") => Some(BinOp::Rem),
            Tok::Punct("&=") => Some(BinOp::BitAnd),
            Tok::Punct("|=") => Some(BinOp::BitOr),
            Tok::Punct("^=") => Some(BinOp::BitXor),
            Tok::Punct("<<=") => Some(BinOp::Shl),
            Tok::Punct(">>=") => Some(BinOp::Shr),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let rhs = self.assign_expr()?;
            return Ok(self.mk(lhs.pos, ExprKind::AssignOp(op, Box::new(lhs), Box::new(rhs))));
        }
        Ok(lhs)
    }

    fn expr_ends(&self) -> bool {
        matches!(self.peek(), Tok::Punct(";") | Tok::Punct("}") | Tok::Punct(")") | Tok::Punct("]") | Tok::Punct(",") | Tok::Eof)
            || (self.no_struct && self.is_punct("{"))
            || self.is_punct("=>")
    }

    fn closure(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        let is_move = self.eat_kw("move");
        let mut params = Vec::new();
        if !self.eat_punct("||") {
            self.expect_punct("|")?;
            while !self.is_punct("|") {
                let pat = self.pattern_no_alt()?;
                let ty = if self.eat_punct(":") { Some(self.ty()?) } else { None };
                params.push(ClosureParam { pat, ty });
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("|")?;
        }
        let (ret, body) = if self.eat_punct("->") {
            let t = self.ty()?;
            let b = self.block()?;
            let bp = b.pos;
            (Some(t), self.mk(bp, ExprKind::Block(b)))
        } else {
            (None, self.assign_expr()?)
        };
        Ok(self.mk(pos, ExprKind::Closure { params, ret, body: Box::new(body), is_move }))
    }

    fn range_expr(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        if self.is_punct("..") || self.is_punct("..=") {
            let incl = self.bump().tok == Tok::Punct("..=");
            let hi = if self.range_end() { None } else { Some(Box::new(self.bin_expr(1)?)) };
            return Ok(self.mk(pos, ExprKind::Range(None, hi, incl)));
        }
        let lo = self.bin_expr(1)?;
        if self.is_punct("..") || self.is_punct("..=") {
            let incl = self.bump().tok == Tok::Punct("..=");
            let hi = if self.range_end() { None } else { Some(Box::new(self.bin_expr(1)?)) };
            return Ok(self.mk(lo.pos, ExprKind::Range(Some(Box::new(lo)), hi, incl)));
        }
        Ok(lo)
    }

    fn range_end(&self) -> bool {
        self.expr_ends() || self.is_punct("{") && self.no_struct
    }

    fn bin_prec(&self) -> Option<(BinOp, u8)> {
        let op = match self.peek() {
            Tok::Punct(p) => *p,
            _ => return None,
        };
        Some(match op {
            "||" => (BinOp::Or, 1),
            "&&" => (BinOp::And, 2),
            "==" => (BinOp::Eq, 3),
            "!=" => (BinOp::Ne, 3),
            "<" => (BinOp::Lt, 3),
            ">" => (BinOp::Gt, 3),
            "<=" => (BinOp::Le, 3),
            ">=" => (BinOp::Ge, 3),
            "|" => (BinOp::BitOr, 4),
            "^" => (BinOp::BitXor, 5),
            "&" => (BinOp::BitAnd, 6),
            "<<" => (BinOp::Shl, 7),
            ">>" => (BinOp::Shr, 7),
            "+" => (BinOp::Add, 8),
            "-" => (BinOp::Sub, 8),
            "*" => (BinOp::Mul, 9),
            "/" => (BinOp::Div, 9),
            "%" => (BinOp::Rem, 9),
            _ => return None,
        })
    }

    fn bin_expr(&mut self, min: u8) -> PResult<Expr> {
        let lhs = self.cast_expr()?;
        self.binary_rest(lhs, min)
    }

    fn binary_rest(&mut self, lhs: Expr, min: u8) -> PResult<Expr> {
        let depth = self.depth;
        let r = self.binary_chain(lhs, min);
        self.depth = depth;
        r
    }

    fn binary_chain(&mut self, mut lhs: Expr, min: u8) -> PResult<Expr> {
        while let Some((op, prec)) = self.bin_prec() {
            self.deeper(1)?;
            if prec < min {
                break;
            }
            let op_tok = self.bump();
            let rhs = self.bin_expr(prec + 1)?;
            let pos = self.site(lhs.pos, &op_tok);
            lhs = self.mk(pos, ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)));
            if prec == 3 && self.bin_prec().map(|x| x.1) == Some(3) {
                return self.err("comparison operators cannot be chained");
            }
        }
        Ok(lhs)
    }

    fn cast_expr(&mut self) -> PResult<Expr> {
        let e = self.unary_expr()?;
        let depth = self.depth;
        let r = self.cast_chain(e);
        self.depth = depth;
        r
    }

    fn cast_chain(&mut self, mut e: Expr) -> PResult<Expr> {
        while self.is_kw("as") {
            self.deeper(1)?;
            self.bump();
            let t = self.ty()?;
            let pos = e.pos;
            e = self.mk(pos, ExprKind::Cast(Box::new(e), t));
        }
        Ok(e)
    }

    fn unary_expr(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        if self.eat_punct("-") {
            let e = self.nested(|p| p.unary_expr())?;
            return Ok(self.mk(pos, ExprKind::Unary(UnOp::Neg, Box::new(e))));
        }
        if self.eat_punct("!") {
            let e = self.nested(|p| p.unary_expr())?;
            return Ok(self.mk(pos, ExprKind::Unary(UnOp::Not, Box::new(e))));
        }
        if self.eat_punct("*") {
            let e = self.nested(|p| p.unary_expr())?;
            return Ok(self.mk(pos, ExprKind::Unary(UnOp::Deref, Box::new(e))));
        }
        if self.is_punct("&&") {
            self.bump();
            let m = self.eat_kw("mut");
            let e = self.nested(|p| p.unary_expr())?;
            let inner = self.mk(Pos { col: pos.col + 1, ..pos }, ExprKind::Ref(m, Box::new(e)));
            return Ok(self.mk(pos, ExprKind::Ref(false, Box::new(inner))));
        }
        if self.eat_punct("&") {
            let m = self.eat_kw("mut");
            let e = self.nested(|p| p.unary_expr())?;
            return Ok(self.mk(pos, ExprKind::Ref(m, Box::new(e))));
        }
        let e = self.primary()?;
        self.postfix(e)
    }

    /// Position of an expression built from `lhs` and the operator `op`: an
    /// operator written in a macro body puts it at the invocation, as rustc
    /// reports panics of expressions that mix body and argument tokens.
    fn site(&self, lhs: Pos, op: &Token) -> Pos {
        if op.gen > 0 {
            op.pos
        } else {
            lhs
        }
    }

    fn postfix(&mut self, e: Expr) -> PResult<Expr> {
        let depth = self.depth;
        let r = self.postfix_chain(e);
        self.depth = depth;
        r
    }

    fn postfix_chain(&mut self, mut e: Expr) -> PResult<Expr> {
        loop {
            if self.is_punct("?") || self.is_punct(".") || self.is_punct("(") || self.is_punct("[") {
                self.deeper(1)?;
            }
            let op_tok = self.toks[self.i].clone();
            let base = self.site(e.pos, &op_tok);
            if self.is_punct("?") {
                let pos = self.bump().pos;
                let _ = pos;
                let p = base;
                e = self.mk(p, ExprKind::Try(Box::new(e)));
            } else if self.is_punct(".") {
                self.bump();
                match self.peek().clone() {
                    Tok::Int(n, None) => {
                        self.bump();
                        let p = base;
                        e = self.mk(p, ExprKind::TupleField(Box::new(e), n as usize));
                    }
                    Tok::Float(_, None) => {
                        return self.err("nested tuple fields like `.0.1` must be written `.0 .1` in v0");
                    }
                    Tok::Ident(name) if name == "await" => return Err(Diag::new("H010", "`.await` is not supported in v0", self.pos())),
                    Tok::Ident(name) => {
                        let name_pos = self.bump().pos;
                        let mut generics = Vec::new();
                        if self.is_punct("::") {
                            self.bump();
                            self.expect_punct("<")?;
                            while !self.is_punct(">") && !self.is_punct(">>") {
                                generics.push(self.ty()?);
                                if !self.eat_punct(",") {
                                    break;
                                }
                            }
                            self.expect_gt()?;
                        }
                        if self.is_punct("(") {
                            let args = self.call_args()?;
                            let p = base;
                            e = self.mk(p, ExprKind::MethodCall { recv: Box::new(e), name, name_pos, generics, args });
                        } else {
                            let p = base;
                            e = self.mk(p, ExprKind::Field(Box::new(e), name));
                        }
                    }
                    _ => return self.err(format!("expected field or method, found {}", self.describe())),
                }
            } else if self.is_punct("(") {
                let args = self.call_args()?;
                let p = base;
                e = self.mk(p, ExprKind::Call(Box::new(e), args));
            } else if self.is_punct("[") {
                let bpos = self.bump().pos;
                let idx = self.expr_ns(false)?;
                self.expect_punct("]")?;
                let p = base;
                e = self.mk(p, ExprKind::Index(Box::new(e), Box::new(idx), bpos));
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn call_args(&mut self) -> PResult<Vec<Expr>> {
        self.expect_punct("(")?;
        let open = self.i - 1;
        let args = self.in_group(open, vec![], |p| {
            let mut args = Vec::new();
            while !p.is_punct(")") {
                args.push(p.expr_ns(false)?);
                if !p.eat_punct(",") {
                    break;
                }
            }
            if !p.is_punct(")") {
                return p.after_expr_err(&[")", ","]);
            }
            Ok(args)
        })?;
        self.expect_punct(")")?;
        Ok(args)
    }

    fn label(&mut self) -> Option<String> {
        if let Tok::Lifetime(l) = self.peek().clone() {
            if self.is_punct_at(1, ":") {
                self.bump();
                self.bump();
                return Some(l);
            }
        }
        None
    }

    fn cond(&mut self) -> PResult<Expr> {
        if self.is_kw("let") {
            let pos = self.bump().pos;
            let pat = self.pattern()?;
            self.expect_punct("=")?;
            let save = self.no_struct;
            self.no_struct = true;
            let e = self.bin_expr_no_lazy()?;
            self.no_struct = save;
            if self.is_punct("&&") {
                return Err(Diag::new("H010", "let chains are not supported", self.pos()));
            }
            return Ok(self.mk(pos, ExprKind::Let(pat, Box::new(e))));
        }
        self.expr_ns(true)
    }

    /// scrutinee of `if let`: binary expression excluding `&&`/`||`
    fn bin_expr_no_lazy(&mut self) -> PResult<Expr> {
        let lhs = self.cast_expr()?;
        self.binary_rest(lhs, 3)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        if self.is_punct("<") {
            let path = self.qualified_path()?;
            return Ok(self.mk(pos, ExprKind::Path(path)));
        }
        match self.peek().clone() {
            Tok::Int(v, s) => {
                self.bump();
                Ok(self.mk(pos, ExprKind::Lit(Lit::Int(v, s))))
            }
            Tok::Float(v, s) => {
                self.bump();
                Ok(self.mk(pos, ExprKind::Lit(Lit::Float(v, s))))
            }
            Tok::Str(s) => {
                self.bump();
                Ok(self.mk(pos, ExprKind::Lit(Lit::Str(s))))
            }
            Tok::Char(c) => {
                self.bump();
                Ok(self.mk(pos, ExprKind::Lit(Lit::Char(c))))
            }
            Tok::Byte(b) => {
                self.bump();
                Ok(self.mk(pos, ExprKind::Lit(Lit::Byte(b))))
            }
            Tok::Lifetime(_) => {
                let label = self.label();
                if self.is_kw("loop") || self.is_kw("while") || self.is_kw("for") {
                    self.loop_expr(label)
                } else if self.is_punct("{") {
                    Err(Diag::new("H010", "labeled blocks are not supported in v0", pos))
                } else {
                    self.err("expected loop after label")
                }
            }
            Tok::Punct("(") => {
                self.bump();
                let open = self.i - 1;
                let (mut es, trailing) = self.in_group(open, (vec![], true), |p| {
                    let mut es = Vec::new();
                    let mut trailing = false;
                    while !p.is_punct(")") {
                        es.push(p.expr_ns(false)?);
                        trailing = false;
                        if !p.eat_punct(",") {
                            break;
                        }
                        trailing = true;
                    }
                    if !p.is_punct(")") {
                        return p.after_expr_err(&[")", ","]);
                    }
                    Ok((es, trailing))
                })?;
                self.expect_punct(")")?;
                if es.len() == 1 && !trailing {
                    let e = es.pop().unwrap();
                    // keep inner expr; parenthesised
                    return Ok(e);
                }
                Ok(self.mk(pos, ExprKind::Tuple(es)))
            }
            Tok::Punct("[") => {
                self.bump();
                let open = self.i - 1;
                let kind = self.in_group(open, ExprKind::Array(vec![]), |p| {
                    if p.is_punct("]") {
                        return Ok(ExprKind::Array(vec![]));
                    }
                    let first = p.expr_ns(false)?;
                    if p.eat_punct(";") {
                        let n = p.expr_ns(false)?;
                        p.at_close("]")?;
                        return Ok(ExprKind::ArrayRepeat(Box::new(first), Box::new(n)));
                    }
                    let mut es = vec![first];
                    while p.eat_punct(",") {
                        if p.is_punct("]") {
                            break;
                        }
                        es.push(p.expr_ns(false)?);
                    }
                    if !p.is_punct("]") {
                        return p.after_expr_err(&[",", "]"]);
                    }
                    Ok(ExprKind::Array(es))
                })?;
                self.expect_punct("]")?;
                Ok(self.mk(pos, kind))
            }
            Tok::Punct("{") => {
                let b = self.block_ns()?;
                Ok(self.mk(pos, ExprKind::Block(b)))
            }
            Tok::Ident(k) => match k.as_str() {
                "true" | "false" => {
                    self.bump();
                    Ok(self.mk(pos, ExprKind::Lit(Lit::Bool(k == "true"))))
                }
                "if" => self.if_expr(),
                "match" => {
                    self.bump();
                    let scrut = self.expr_ns(true)?;
                    self.expect_punct("{")?;
                    let mut arms = Vec::new();
                    while !self.is_punct("}") {
                        let apos = self.pos();
                        let pat = self.pattern()?;
                        let guard = if self.eat_kw("if") { Some(self.expr_ns(false)?) } else { None };
                        if self.recover && self.is_punct("}") {
                            // rustc reports it and goes on
                            self.errors.push(Diag::new("H001", "`match` arm with no body", apos));
                            continue;
                        }
                        if self.recover && guard.is_none() && self.is_punct(",") {
                            // `1, 2 => ..`: rustc takes the alternatives as one pattern
                            self.errors.push(Diag::new("H001", "unexpected `,` in pattern", self.toks[self.i].orig));
                            while self.eat_punct(",") {
                                if self.is_punct("}") {
                                    break;
                                }
                                self.pattern()?;
                            }
                            if self.is_punct("}") {
                                continue;
                            }
                        }
                        self.expect_punct("=>")?;
                        let body_block_like = self.is_punct("{");
                        let body = if body_block_like {
                            let bp = self.pos();
                            let b = self.block_ns()?;
                            let e = self.mk(bp, ExprKind::Block(b));
                            if self.is_punct(".") || self.is_punct("?") {
                                let e = self.postfix(e)?;
                                self.binary_rest(e, 1)?
                            } else {
                                e
                            }
                        } else {
                            self.expr_ns(false)?
                        };
                        arms.push(Arm { pat, guard, body, pos: apos });
                        if self.eat_punct(",") {
                            continue;
                        }
                        if !body_block_like && !self.is_punct("}") {
                            return self.err(format!("expected `,` after match arm, found {}", self.describe()));
                        }
                    }
                    self.expect_punct("}")?;
                    Ok(self.mk(pos, ExprKind::Match(Box::new(scrut), arms)))
                }
                "loop" | "while" | "for" => self.loop_expr(None),
                "unsafe" => Err(Diag::new("H010", "`unsafe` is not supported in hrust", pos)),
                "async" => Err(Diag::new("H010", "`async` is not supported in v0", pos)),
                _ => {
                    if KEYWORDS.contains(&k.as_str()) && k != "self" && k != "Self" && k != "crate" && k != "super" {
                        return self.err(format!("expected expression, found keyword `{}`", k));
                    }
                    let start = self.i;
                    let path = self.path(true)?;
                    if self.is_punct("!") && path.segs.len() == 1 && !self.is_punct_at(1, "=") {
                        if self.find_macro(&path.segs[0].name).is_some() && self.i == start + 1 {
                            self.i = start;
                            self.expand_at(Ctx::Expr)?;
                            return self.primary();
                        }
                        self.bump();
                        return self.macro_call(path.segs[0].name.clone(), pos);
                    }
                    if self.is_punct("{") && !self.no_struct && self.looks_like_struct_lit(&path) {
                        return self.struct_lit(path);
                    }
                    Ok(self.mk(pos, ExprKind::Path(path)))
                }
            },
            _ => self.err(format!("expected expression, found {}", self.describe())),
        }
    }

    fn looks_like_struct_lit(&self, path: &Path) -> bool {
        // `Name {` followed by `}` / `ident :` / `ident ,` / `ident }` / `..`
        let first_upper = path.last().chars().next().map(|c| c.is_uppercase()).unwrap_or(false);
        if !first_upper {
            return false;
        }
        match self.peek_at(1) {
            Tok::Punct("}") => true,
            Tok::Punct("..") => true,
            Tok::Ident(_) => matches!(self.peek_at(2), Tok::Punct(":") | Tok::Punct(",") | Tok::Punct("}")),
            _ => false,
        }
    }

    fn block_ns(&mut self) -> PResult<Block> {
        let save = self.no_struct;
        self.no_struct = false;
        let b = self.block();
        self.no_struct = save;
        b
    }

    fn struct_lit(&mut self, path: Path) -> PResult<Expr> {
        let pos = path.pos;
        self.expect_punct("{")?;
        let open = self.i - 1;
        let (fields, base) = self.in_group(open, (vec![], None), |s| {
            let mut fields = Vec::new();
            let mut base = None;
            while !s.is_punct("}") {
                if s.eat_punct("..") {
                    base = Some(Box::new(s.expr_ns(false)?));
                    break;
                }
                let (name, fpos) = s.ident()?;
                let value = if s.eat_punct(":") {
                    s.expr_ns(false)?
                } else {
                    let p = Path {
                        segs: vec![PathSeg { name: name.clone(), generics: vec![], assoc: vec![], lifetimes: vec![], pos: fpos }],
                        pos: fpos,
                    };
                    s.mk(fpos, ExprKind::Path(p))
                };
                fields.push((name, value, fpos));
                if !s.eat_punct(",") {
                    break;
                }
            }
            s.at_close("}")?;
            Ok((fields, base))
        })?;
        self.expect_punct("}")?;
        Ok(self.mk(pos, ExprKind::Struct { path, fields, base }))
    }

    fn if_expr(&mut self) -> PResult<Expr> {
        let pos = self.expect_kw("if")?;
        let cond = self.cond()?;
        let then = self.block_ns()?;
        let els = if self.eat_kw("else") {
            if self.is_kw("if") {
                Some(Box::new(self.nested(|p| p.if_expr())?))
            } else {
                let bp = self.pos();
                let b = self.block_ns()?;
                Some(Box::new(self.mk(bp, ExprKind::Block(b))))
            }
        } else {
            None
        };
        Ok(self.mk(pos, ExprKind::If(Box::new(cond), then, els)))
    }

    fn loop_expr(&mut self, label: Option<String>) -> PResult<Expr> {
        let pos = self.pos();
        if self.eat_kw("loop") {
            let b = self.block_ns()?;
            return Ok(self.mk(pos, ExprKind::Loop(b, label)));
        }
        if self.eat_kw("while") {
            let c = self.cond()?;
            let b = self.block_ns()?;
            return Ok(self.mk(pos, ExprKind::While(Box::new(c), b, label)));
        }
        self.expect_kw("for")?;
        let pat = self.pattern()?;
        self.expect_kw("in")?;
        let it = self.expr_ns(true)?;
        let b = self.block_ns()?;
        Ok(self.mk(pos, ExprKind::For(pat, Box::new(it), b, label)))
    }

    // ---------------------------------------------------------------- macros

    fn macro_call(&mut self, name: String, pos: Pos) -> PResult<Expr> {
        let close = match self.peek() {
            Tok::Punct("(") => ")",
            Tok::Punct("[") => "]",
            Tok::Punct("{") => "}",
            _ => return self.err("expected macro delimiter"),
        };
        self.bump();
        let save = self.no_struct;
        self.no_struct = false;
        let open = self.i - 1;
        let r = self.macro_body(&name, close, pos).and_then(|m| self.at_close(close).map(|_| m));
        self.no_struct = save;
        let m = match r {
            Ok(m) => m,
            Err(mut d) if self.recover && d.code == "H001" => {
                // rustc expands std macros after parsing: their errors come later
                if let Some(c) = group_end(&self.toks, open) {
                    let found = format!("found `{}`", close);
                    if d.pos == self.toks[c].orig && d.msg.ends_with(&found) {
                        d.msg = format!("{}found end of macro arguments", &d.msg[..d.msg.len() - found.len()]);
                    }
                    self.i = c;
                }
                self.exp_errors.push(d);
                MacroCall::Vec(vec![])
            }
            Err(d) => return Err(d),
        };
        self.expect_punct(close)?;
        Ok(self.mk(pos, ExprKind::Macro(m)))
    }

    fn macro_body(&mut self, name: &str, close: &str, pos: Pos) -> PResult<MacroCall> {
        match name {
            "println" | "print" | "eprintln" | "eprint" | "format" | "panic" | "unreachable" | "todo" | "unimplemented" => {
                let fmt = if self.is_punct(close) { None } else { Some(self.format_args(close)?) };
                if fmt.is_none() && matches!(name, "print" | "eprint" | "format") {
                    return Err(Diag::new("H001", format!("`{}!` requires a format string", name), pos));
                }
                Ok(MacroCall::Fmt { name: name.to_string(), fmt })
            }
            "write" | "writeln" => {
                let target = self.expr()?;
                let fmt = if self.eat_punct(",") && !self.is_punct(close) { Some(self.format_args(close)?) } else { None };
                if fmt.is_none() && name == "write" {
                    return Err(Diag::new("H001", "`write!` requires a format string", pos));
                }
                Ok(MacroCall::Write { target: Box::new(target), newline: name == "writeln", fmt })
            }
            "vec" => {
                if self.is_punct(close) {
                    return Ok(MacroCall::Vec(vec![]));
                }
                let first = self.expr()?;
                if self.eat_punct(";") {
                    let n = self.expr()?;
                    return Ok(MacroCall::VecRepeat(Box::new(first), Box::new(n)));
                }
                let mut es = vec![first];
                while self.eat_punct(",") {
                    if self.is_punct(close) {
                        break;
                    }
                    es.push(self.expr()?);
                }
                if !self.is_punct(close) {
                    // std's `vec!` is a `macro_rules!`
                    return self.err(format!("no rules expected `{}`", tok_text(self.peek())));
                }
                Ok(MacroCall::Vec(es))
            }
            "assert" | "debug_assert" => {
                let start = self.i;
                let cond = self.expr()?;
                let text = self.tokens_text(start, self.i);
                let fmt = if self.eat_punct(",") && !self.is_punct(close) { Some(self.format_args(close)?) } else { None };
                Ok(MacroCall::Assert { cond: Box::new(cond), text, fmt })
            }
            "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => {
                let left = self.expr()?;
                self.expect_punct(",")?;
                let right = self.expr()?;
                let fmt = if self.eat_punct(",") && !self.is_punct(close) { Some(self.format_args(close)?) } else { None };
                Ok(MacroCall::AssertCmp { eq: name.ends_with("eq"), left: Box::new(left), right: Box::new(right), fmt })
            }
            "matches" => {
                let e = self.expr()?;
                self.expect_punct(",")?;
                let p = self.pattern()?;
                let g = if self.eat_kw("if") { Some(Box::new(self.expr()?)) } else { None };
                self.eat_punct(",");
                Ok(MacroCall::Matches(Box::new(e), p, g))
            }
            _ if STD_MACROS.contains(&name) => Err(Diag::new("H010", format!("macro `{}!` is not supported in v0", name), pos)),
            _ => Err(Diag::new("H002", format!("cannot find macro `{}` in this scope", name), pos)),
        }
    }

    /// Reconstruct source text of tokens (for assert! messages), rustc-style spacing.
    fn tokens_text(&self, a: usize, b: usize) -> String {
        let mut s = String::new();
        let mut prev: Option<&Token> = None;
        // parentheses a macro put around an `expr` fragment are not in the text
        let mut skip = vec![false; b - a];
        for k in a..b {
            let t = &self.toks[k];
            if t.gen > 0 && t.tok == Tok::Punct("(") {
                if let Some(e) = group_end(&self.toks, k) {
                    if e < b && self.toks[e].gen == t.gen && self.toks[e].orig == t.orig {
                        skip[k - a] = true;
                        skip[e - a] = true;
                    }
                }
            }
        }
        for (k, t) in self.toks[a..b].iter().enumerate() {
            if skip[k] {
                continue;
            }
            // where the tokens are written (a macro body's own text)
            if let Some(p) = prev {
                let p_end_same_line = p.orig.line == t.orig.line && p.orig.file == t.orig.file;
                let p_len = tok_len(&p.tok);
                if !p_end_same_line || p.orig.col + p_len < t.orig.col {
                    s.push(' ');
                }
            }
            s.push_str(&crate::macros::strip_marks(&tok_text(&t.tok)));
            prev = Some(t);
        }
        s
    }

    fn format_args(&mut self, close: &str) -> PResult<FormatArgs> {
        let pos = self.pos();
        let fmt = match self.peek().clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("format argument must be a string literal"),
        };
        let mut args: Vec<Expr> = Vec::new();
        let mut names: Vec<Option<String>> = Vec::new();
        while self.eat_punct(",") {
            if self.is_punct(close) {
                break;
            }
            if matches!(self.peek(), Tok::Ident(_)) && self.is_punct_at(1, "=") && !self.is_punct_at(1, "==") {
                let (n, _) = self.ident()?;
                self.bump();
                args.push(self.expr()?);
                names.push(Some(n));
            } else {
                args.push(self.expr()?);
                names.push(None);
            }
        }
        let pieces = self.parse_fmt_string(&fmt, pos, &mut args, &mut names)?;
        Ok(FormatArgs { pieces, args, pos })
    }

    fn parse_fmt_string(&mut self, fmt: &str, pos: Pos, args: &mut Vec<Expr>, names: &mut Vec<Option<String>>) -> PResult<Vec<Piece>> {
        let cs: Vec<char> = fmt.chars().collect();
        let mut pieces = Vec::new();
        let mut lit = String::new();
        let mut i = 0;
        let mut next_pos_arg = 0usize;
        let explicit = names.len();
        let mut used = vec![false; explicit];
        let err = |m: &str| Diag::new("H001", format!("invalid format string: {}", m), pos);
        while i < cs.len() {
            let c = cs[i];
            if c == '{' {
                if i + 1 < cs.len() && cs[i + 1] == '{' {
                    lit.push('{');
                    i += 2;
                    continue;
                }
                i += 1;
                let mut arg_s = String::new();
                while i < cs.len() && cs[i] != ':' && cs[i] != '}' {
                    arg_s.push(cs[i]);
                    i += 1;
                }
                let arg_s = arg_s.trim().to_string();
                let mut spec = FmtSpec {
                    fill: ' ',
                    align: None,
                    plus: false,
                    alt: false,
                    zero: false,
                    width: None,
                    prec: None,
                    kind: FmtKind::Display,
                };
                let mut star_prec = false;
                if i < cs.len() && cs[i] == ':' {
                    i += 1;
                    let mut sp = String::new();
                    while i < cs.len() && cs[i] != '}' {
                        sp.push(cs[i]);
                        i += 1;
                    }
                    let spc: Vec<char> = sp.chars().collect();
                    let mut j = 0;
                    // fill + align
                    if spc.len() >= 2 && matches!(spc[1], '<' | '>' | '^') {
                        spec.fill = spc[0];
                        spec.align = Some(align_of(spc[1]));
                        j = 2;
                    } else if !spc.is_empty() && matches!(spc[0], '<' | '>' | '^') {
                        spec.align = Some(align_of(spc[0]));
                        j = 1;
                    }
                    if j < spc.len() && spc[j] == '+' {
                        spec.plus = true;
                        j += 1;
                    } else if j < spc.len() && spc[j] == '-' {
                        j += 1;
                    }
                    if j < spc.len() && spc[j] == '#' {
                        spec.alt = true;
                        j += 1;
                    }
                    if j < spc.len() && spc[j] == '0' && !(j + 1 < spc.len() && spc[j + 1] == '$') {
                        spec.zero = true;
                        j += 1;
                    }
                    // width: digits, or `name$` / `N$`
                    let wstart = j;
                    let mut w = String::new();
                    if j < spc.len() && spc[j].is_ascii_digit() {
                        while j < spc.len() && spc[j].is_ascii_digit() {
                            w.push(spc[j]);
                            j += 1;
                        }
                    } else {
                        while j < spc.len() && (spc[j].is_alphanumeric() || spc[j] == '_') {
                            w.push(spc[j]);
                            j += 1;
                        }
                    }
                    if j < spc.len() && spc[j] == '$' {
                        j += 1;
                        spec.width = Some(Count::Arg(self.fmt_arg_ref(&w, args, names, &mut used, pos)?));
                    } else if !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()) {
                        spec.width = Some(Count::Lit(w.parse().map_err(|_| err("bad width"))?));
                    } else {
                        // it was the format type (e.g. `x`, `?`): rewind
                        j = wstart;
                    }
                    if j < spc.len() && spc[j] == '.' {
                        j += 1;
                        if j < spc.len() && spc[j] == '*' {
                            j += 1;
                            star_prec = true;
                        } else {
                            let mut p = String::new();
                            let digits = j < spc.len() && spc[j].is_ascii_digit();
                            while j < spc.len()
                                && (if digits { spc[j].is_ascii_digit() } else { spc[j].is_alphanumeric() || spc[j] == '_' })
                            {
                                p.push(spc[j]);
                                j += 1;
                            }
                            if j < spc.len() && spc[j] == '$' {
                                j += 1;
                                spec.prec = Some(Count::Arg(self.fmt_arg_ref(&p, args, names, &mut used, pos)?));
                            } else {
                                spec.prec = Some(Count::Lit(p.parse().map_err(|_| err("bad precision"))?));
                            }
                        }
                    }
                    let rest: String = spc[j..].iter().collect();
                    spec.kind = match rest.as_str() {
                        "" => FmtKind::Display,
                        "?" => FmtKind::Debug,
                        "x" => FmtKind::LowerHex,
                        "X" => FmtKind::UpperHex,
                        "o" => FmtKind::Octal,
                        "b" => FmtKind::Binary,
                        "e" => FmtKind::LowerExp,
                        "E" => FmtKind::UpperExp,
                        "x?" | "X?" => FmtKind::Debug,
                        _ => return Err(err(&format!("unknown format trait `{}`", rest))),
                    };
                }
                if i >= cs.len() {
                    return Err(err("expected `}`"));
                }
                i += 1; // '}'
                if star_prec {
                    if next_pos_arg >= explicit {
                        return Err(err("missing argument for `.*`"));
                    }
                    used[next_pos_arg] = true;
                    spec.prec = Some(Count::Arg(next_pos_arg));
                    next_pos_arg += 1;
                }
                let idx = if arg_s.is_empty() {
                    let k = next_pos_arg;
                    next_pos_arg += 1;
                    if k >= explicit {
                        return Err(err(&format!("{} positional arguments in format string, but there are fewer arguments", k + 1)));
                    }
                    used[k] = true;
                    k
                } else {
                    self.fmt_arg_ref(&arg_s, args, names, &mut used, pos)?
                };
                if !lit.is_empty() {
                    pieces.push(Piece::Lit(std::mem::take(&mut lit)));
                }
                pieces.push(Piece::Arg(idx, spec));
            } else if c == '}' {
                if i + 1 < cs.len() && cs[i + 1] == '}' {
                    lit.push('}');
                    i += 2;
                    continue;
                }
                return Err(err("unmatched `}` found"));
            } else {
                lit.push(c);
                i += 1;
            }
        }
        if !lit.is_empty() {
            pieces.push(Piece::Lit(lit));
        }
        if let Some(k) = used.iter().position(|u| !u) {
            return Err(Diag::new(
                "H001",
                if names[k].is_some() { "named argument never used" } else { "argument never used" },
                args[k].pos,
            ));
        }
        Ok(pieces)
    }

    fn fmt_arg_ref(
        &mut self,
        s: &str,
        args: &mut Vec<Expr>,
        names: &mut Vec<Option<String>>,
        used: &mut [bool],
        pos: Pos,
    ) -> PResult<usize> {
        if let Ok(n) = s.parse::<usize>() {
            if n >= used.len() {
                return Err(Diag::new("H001", format!("invalid reference to positional argument {}", n), pos));
            }
            used[n] = true;
            return Ok(n);
        }
        if let Some(k) = names.iter().position(|x| x.as_deref() == Some(s)) {
            if k < used.len() {
                used[k] = true;
            }
            return Ok(k);
        }
        if s.is_empty() || !(s.chars().next().unwrap().is_alphabetic() || s.starts_with('_')) {
            return Err(Diag::new("H001", format!("invalid format argument `{}`", s), pos));
        }
        // implicit capture
        let path = Path { segs: vec![PathSeg { name: s.to_string(), generics: vec![], assoc: vec![], lifetimes: vec![], pos }], pos };
        let e = self.mk(pos, ExprKind::Path(path));
        args.push(e);
        names.push(Some(s.to_string()));
        Ok(args.len() - 1)
    }

    // ---------------------------------------------------------------- patterns

    pub fn pattern(&mut self) -> PResult<Pat> {
        self.nested(|p| p.pattern_nested())
    }

    fn pattern_nested(&mut self) -> PResult<Pat> {
        let pos = self.pos();
        self.eat_punct("|");
        let first = self.pattern_no_alt()?;
        if self.is_punct("|") {
            let mut alts = vec![first];
            while self.eat_punct("|") {
                alts.push(self.pattern_no_alt()?);
            }
            return Ok(Pat { id: self.id(), pos, kind: PatKind::Or(alts) });
        }
        Ok(first)
    }

    fn mkp(&mut self, pos: Pos, kind: PatKind) -> Pat {
        Pat { id: self.id(), pos, kind }
    }

    fn lit_pat_expr(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        let neg = self.eat_punct("-");
        let e = match self.peek().clone() {
            Tok::Int(v, s) => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Int(v, s)))
            }
            Tok::Float(v, s) => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Float(v, s)))
            }
            Tok::Char(c) => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Char(c)))
            }
            Tok::Byte(c) => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Byte(c)))
            }
            Tok::Str(s) => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Str(s)))
            }
            Tok::Ident(k) if k == "true" || k == "false" => {
                self.bump();
                self.mk(pos, ExprKind::Lit(Lit::Bool(k == "true")))
            }
            Tok::Ident(_) => {
                let p = self.path(true)?;
                self.mk(pos, ExprKind::Path(p))
            }
            _ => return self.err(format!("expected pattern, found {}", self.describe())),
        };
        if neg {
            Ok(self.mk(pos, ExprKind::Unary(UnOp::Neg, Box::new(e))))
        } else {
            Ok(e)
        }
    }

    fn pattern_no_alt(&mut self) -> PResult<Pat> {
        self.nested(|p| p.pattern_no_alt_nested())
    }

    fn pattern_no_alt_nested(&mut self) -> PResult<Pat> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Punct("..") => {
                self.bump();
                Ok(self.mkp(pos, PatKind::Rest))
            }
            Tok::Punct("&") | Tok::Punct("&&") => {
                let double = self.is_punct("&&");
                self.bump();
                let m = self.eat_kw("mut");
                let inner = self.pattern_no_alt()?;
                let p = self.mkp(pos, PatKind::Ref(Box::new(inner), m));
                if double {
                    return Ok(self.mkp(pos, PatKind::Ref(Box::new(p), false)));
                }
                Ok(p)
            }
            Tok::Punct("(") => {
                self.bump();
                let mut ps = Vec::new();
                let mut trailing = false;
                while !self.is_punct(")") {
                    ps.push(self.pattern()?);
                    trailing = false;
                    if !self.eat_punct(",") {
                        break;
                    }
                    trailing = true;
                }
                self.expect_punct(")")?;
                if ps.len() == 1 && !trailing {
                    return Ok(ps.pop().unwrap());
                }
                Ok(self.mkp(pos, PatKind::Tuple(ps)))
            }
            Tok::Punct("[") => {
                self.bump();
                let mut ps = Vec::new();
                while !self.is_punct("]") {
                    ps.push(self.pattern()?);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("]")?;
                Ok(self.mkp(pos, PatKind::Slice(ps)))
            }
            Tok::Ident(k) if k == "_" => {
                self.bump();
                Ok(self.mkp(pos, PatKind::Wild))
            }
            Tok::Ident(k) if k == "ref" || k == "mut" => {
                let mut by_ref = ByRef::No;
                let mut mutable = false;
                if self.eat_kw("ref") {
                    by_ref = ByRef::Ref;
                    if self.eat_kw("mut") {
                        by_ref = ByRef::RefMut;
                    }
                } else {
                    self.bump();
                    mutable = true;
                }
                let (name, npos) = self.ident()?;
                let sub = if self.eat_punct("@") { Some(Box::new(self.pattern_no_alt()?)) } else { None };
                Ok(self.mkp(npos, PatKind::Ident { name, mutable, by_ref, sub }))
            }
            Tok::Ident(k) if !KEYWORDS.contains(&k.as_str()) || k == "Self" || k == "crate" || k == "self" => {
                // path or binding
                let single = !self.is_punct_at(1, "::")
                    && !self.is_punct_at(1, "(")
                    && !self.is_punct_at(1, "{")
                    && !self.is_punct_at(1, "..=")
                    && !self.is_punct_at(1, "...")
                    && !self.is_punct_at(1, "..");
                if single {
                    self.bump();
                    if self.eat_punct("@") {
                        let sub = self.pattern_no_alt()?;
                        return Ok(self.mkp(pos, PatKind::Ident { name: k, mutable: false, by_ref: ByRef::No, sub: Some(Box::new(sub)) }));
                    }
                    return Ok(self.mkp(pos, PatKind::Ident { name: k, mutable: false, by_ref: ByRef::No, sub: None }));
                }
                if self.is_punct_at(1, "..=") || self.is_punct_at(1, "...") || (self.is_punct_at(1, "..") && !self.is_punct_at(1, "::")) {
                    return self.range_pat(pos);
                }
                let path = self.path(true)?;
                if self.is_punct("..=") || self.is_punct("...") {
                    let lo = self.mk(pos, ExprKind::Path(path));
                    self.bump();
                    let hi = self.lit_pat_expr()?;
                    return Ok(self.mkp(pos, PatKind::Range(Some(Box::new(lo)), Some(Box::new(hi)), true)));
                }
                if self.eat_punct("(") {
                    let mut ps = Vec::new();
                    while !self.is_punct(")") {
                        ps.push(self.pattern()?);
                        if !self.eat_punct(",") {
                            break;
                        }
                    }
                    self.expect_punct(")")?;
                    return Ok(self.mkp(pos, PatKind::TupleStruct(path, ps)));
                }
                if self.eat_punct("{") {
                    let mut fs = Vec::new();
                    let mut rest = false;
                    while !self.is_punct("}") {
                        if self.eat_punct("..") {
                            rest = true;
                            break;
                        }
                        let fpos = self.pos();
                        let mut by_ref = ByRef::No;
                        let mut mutable = false;
                        if self.eat_kw("ref") {
                            by_ref = if self.eat_kw("mut") { ByRef::RefMut } else { ByRef::Ref };
                        } else if self.eat_kw("mut") {
                            mutable = true;
                        }
                        let (fname, _) = self.ident()?;
                        let p = if by_ref == ByRef::No && !mutable && self.eat_punct(":") {
                            self.pattern()?
                        } else {
                            self.mkp(fpos, PatKind::Ident { name: fname.clone(), mutable, by_ref, sub: None })
                        };
                        fs.push((fname, p));
                        if !self.eat_punct(",") {
                            break;
                        }
                    }
                    self.expect_punct("}")?;
                    return Ok(self.mkp(pos, PatKind::Struct(path, fs, rest)));
                }
                Ok(self.mkp(pos, PatKind::Path(path)))
            }
            _ => self.range_pat(pos),
        }
    }

    fn range_pat(&mut self, pos: Pos) -> PResult<Pat> {
        let lo = self.lit_pat_expr()?;
        if self.is_punct("..=") || self.is_punct("...") {
            self.bump();
            let hi = self.lit_pat_expr()?;
            return Ok(self.mkp(pos, PatKind::Range(Some(Box::new(lo)), Some(Box::new(hi)), true)));
        }
        if self.is_punct("..") {
            self.bump();
            if matches!(self.peek(), Tok::Int(..) | Tok::Char(_) | Tok::Float(..)) || self.is_punct("-") {
                let hi = self.lit_pat_expr()?;
                return Ok(self.mkp(pos, PatKind::Range(Some(Box::new(lo)), Some(Box::new(hi)), false)));
            }
            return Ok(self.mkp(pos, PatKind::Range(Some(Box::new(lo)), None, false)));
        }
        Ok(self.mkp(pos, PatKind::Lit(Box::new(lo))))
    }
}

fn align_of(c: char) -> Align {
    match c {
        '<' => Align::Left,
        '>' => Align::Right,
        _ => Align::Center,
    }
}

fn is_open_tok(t: &Tok) -> bool {
    matches!(t, Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{"))
}

fn is_close_tok(t: &Tok) -> bool {
    matches!(t, Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}"))
}

/// Delimiters must balance before parsing, as rustc's token trees: a closing
/// delimiter that does not match is reported at the unclosed one, one with
/// nothing to close stops there, and an unclosed one at the end of the file.
pub fn check_delims(toks: &[Token]) -> PResult<()> {
    let mut stack: Vec<&Token> = Vec::new();
    let mut errs = Vec::new();
    for t in toks {
        let close = match &t.tok {
            Tok::Punct(p @ ("(" | "[" | "{")) => {
                let _ = p;
                stack.push(t);
                if stack.len() > MAX_NESTING as usize {
                    // token trees are walked recursively (macros, recovery): stop here
                    return Err(Diag::new("H010", format!("the program nests too deeply (more than {} levels)", MAX_NESTING), t.pos));
                }
                continue;
            }
            Tok::Punct(c @ (")" | "]" | "}")) => *c,
            Tok::Eof => {
                if !stack.is_empty() {
                    errs.push(Diag::new("H001", "this file contains an unclosed delimiter", t.pos));
                }
                break;
            }
            _ => continue,
        };
        let opens = |o: &Token| matches!((&o.tok, close), (Tok::Punct("("), ")") | (Tok::Punct("["), "]") | (Tok::Punct("{"), "}"));
        match stack.last() {
            Some(o) if opens(o) => {
                stack.pop();
            }
            None => {
                errs.push(Diag::new("H001", format!("unexpected closing delimiter: `{}`", close), t.pos));
                break;
            }
            Some(o) => {
                errs.push(Diag::new("H001", format!("mismatched closing delimiter: `{}`", close), o.pos));
                if stack.iter().any(|o| opens(o)) {
                    while let Some(o) = stack.pop() {
                        if opens(o) {
                            break;
                        }
                    }
                } else {
                    stack.pop();
                }
            }
        }
    }
    match Diag::many(errs) {
        Some(d) => Err(d),
        None => Ok(()),
    }
}

fn tok_text(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => s.clone(),
        Tok::Lifetime(s) => format!("'{}", s),
        Tok::Int(v, s) => format!("{}{}", v, s.clone().unwrap_or_default()),
        Tok::Float(v, s) => format!("{:?}{}", v, s.clone().unwrap_or_default()),
        Tok::Str(s) => format!("{:?}", s),
        Tok::Char(c) => format!("{:?}", c),
        Tok::Byte(b) => format!("b{:?}", *b as char),
        Tok::Punct(p) => p.to_string(),
        Tok::Eof => String::new(),
    }
}

fn tok_len(t: &Tok) -> u32 {
    crate::macros::strip_marks(&tok_text(t)).chars().count() as u32
}

/// Replace `impl Trait` in a parameter type with a fresh generic parameter.
fn desugar_impl_arg(t: &mut TypeExpr, generics: &mut Vec<GenericParam>) {
    match t {
        TypeExpr::Impl(bounds, pos) => {
            let name = format!("impl#{}", generics.len());
            let pos = *pos;
            generics.push(GenericParam { name: name.clone(), bounds: std::mem::take(bounds), pos });
            *t = TypeExpr::Path(Path { segs: vec![PathSeg { name, generics: vec![], assoc: vec![], lifetimes: vec![], pos }], pos });
        }
        TypeExpr::Ref(_, inner, _, _) | TypeExpr::Slice(inner, _) | TypeExpr::Array(inner, _, _) => desugar_impl_arg(inner, generics),
        TypeExpr::Tuple(ts, _) => ts.iter_mut().for_each(|x| desugar_impl_arg(x, generics)),
        TypeExpr::Path(p) => {
            for s in p.segs.iter_mut() {
                s.generics.iter_mut().for_each(|x| desugar_impl_arg(x, generics));
            }
        }
        _ => {}
    }
}
