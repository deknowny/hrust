//! `macro_rules!` (spec §2.4): definitions, matching of invocations against the
//! rules and transcription into tokens. The parser expands an invocation where
//! it meets it (item, statement or expression position) by splicing the
//! transcribed tokens into its token stream.
//!
//! Positions: tokens written in a macro body keep their own position (where
//! rustc reports syntax, type and borrow errors in them) with the outermost
//! invocation in `Pos::site` (where rustc reports their panics); tokens matched
//! by a fragment keep their call-site positions.
//!
//! Hygiene: local variables bound by the body (`let`, `for`, closure parameters,
//! `match` arms) are renamed per expansion, so they neither capture nor shadow
//! the caller's variables; names passed in through fragments are not renamed.

use std::collections::{HashMap, HashSet};

use crate::diag::{Diag, Pos};
use crate::lexer::{Tok, Token};

/// rustc's default `recursion_limit`
pub const RECURSION_LIMIT: u16 = 128;

/// Marks a renamed (hygienic) local: `tmp` becomes `tmp′3`; stripped from diagnostics.
pub const HYGIENE_MARK: char = '′';

type PResult<T> = Result<T, Diag>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Frag {
    Expr,
    Ident,
    Ty,
    Tt,
    Literal,
    Block,
    Pat,
    PatParam,
    Stmt,
    Path,
    Lifetime,
    Vis,
    Item,
}

impl Frag {
    fn from_name(s: &str) -> Option<Frag> {
        Some(match s {
            "expr" => Frag::Expr,
            "ident" => Frag::Ident,
            "ty" => Frag::Ty,
            "tt" => Frag::Tt,
            "literal" => Frag::Literal,
            "block" => Frag::Block,
            "pat" => Frag::Pat,
            "pat_param" => Frag::PatParam,
            "stmt" => Frag::Stmt,
            "path" => Frag::Path,
            "lifetime" => Frag::Lifetime,
            "vis" => Frag::Vis,
            "item" => Frag::Item,
            _ => return None,
        })
    }
}

/// Matcher element.
#[derive(Debug)]
enum M {
    Tok(Tok),
    Group(&'static str, Vec<M>),
    Var(String, Frag),
    Rep(Vec<M>, Option<Tok>, char),
}

/// Transcriber element.
#[derive(Debug)]
enum T {
    Tok(Token),
    Group(Token, Vec<T>, Token),
    Var(String, Token),
    Rep(Vec<T>, Option<Token>, char, Pos),
    Crate(Token),
}

#[derive(Debug)]
struct Rule {
    matcher: Vec<M>,
    body: Vec<T>,
}

#[derive(Debug)]
pub struct MacroDef {
    pub name: String,
    rules: Vec<Rule>,
    /// the definition has an error: invocations expand to nothing, silently (as rustc)
    broken: bool,
}

#[derive(Clone, Debug)]
enum Bind {
    One(Vec<Token>, Frag),
    Seq(Vec<Bind>),
}

type Binds = HashMap<String, Bind>;

pub fn close_of(open: &str) -> Option<&'static str> {
    match open {
        "(" => Some(")"),
        "[" => Some("]"),
        "{" => Some("}"),
        _ => None,
    }
}

fn is_open(t: &Tok) -> bool {
    matches!(t, Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{"))
}

fn is_close(t: &Tok) -> bool {
    matches!(t, Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}"))
}

/// Index of the delimiter closing the group opened at `toks[i]`.
pub fn group_end(toks: &[Token], i: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate().skip(i) {
        if is_open(&t.tok) {
            depth += 1;
        } else if is_close(&t.tok) {
            depth -= 1;
            if depth == 0 {
                return Some(k);
            }
        } else if matches!(t.tok, Tok::Eof) {
            return None;
        }
    }
    None
}

fn tok_str(t: &Tok) -> String {
    match t {
        Tok::Ident(s) | Tok::Lifetime(s) => s.clone(),
        Tok::Int(v, s) => format!("{}{}", v, s.as_deref().unwrap_or("")),
        Tok::Float(v, s) => format!("{}{}", v, s.as_deref().unwrap_or("")),
        Tok::Str(s) => format!("{:?}", s),
        Tok::Char(c) => format!("{:?}", c),
        Tok::Byte(b) => format!("b'{}'", *b as char),
        Tok::Punct(p) => p.to_string(),
        Tok::Eof => "end of file".into(),
    }
}

fn err<X>(msg: impl Into<String>, at: &Token) -> PResult<X> {
    Err(Diag::new("H001", msg, at.orig))
}

impl MacroDef {
    /// A macro whose definition has an error.
    pub fn broken(name: String) -> MacroDef {
        MacroDef { name, rules: vec![], broken: true }
    }

    /// Parse the rules of `macro_rules! name { rules }` (`toks` = inside the braces).
    pub fn parse(name: String, toks: &[Token], end: &Token) -> PResult<MacroDef> {
        let mut rules = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            let mj = match (is_open(&toks[i].tok), group_end(toks, i)) {
                (true, Some(j)) => j,
                _ => return err("expected a macro rule `(matcher) => { transcriber }`", &toks[i]),
            };
            let matcher = parse_matcher(&toks[i + 1..mj])?;
            i = mj + 1;
            if i >= toks.len() || toks[i].tok != Tok::Punct("=>") {
                return err("expected `=>` after the macro matcher", toks.get(i).unwrap_or(end));
            }
            i += 1;
            let tj = match toks.get(i).map(|t| (is_open(&t.tok), group_end(toks, i))) {
                Some((true, Some(j))) => j,
                _ => return err("expected the macro transcriber in `{ }`", toks.get(i).unwrap_or(end)),
            };
            let body = parse_trans(&toks[i + 1..tj])?;
            i = tj + 1;
            rules.push(Rule { matcher, body });
            if i < toks.len() {
                if toks[i].tok != Tok::Punct(";") {
                    return err("expected `;` between macro rules", &toks[i]);
                }
                i += 1;
            }
        }
        if rules.is_empty() {
            return err(format!("macro `{}` has no rules", name), end);
        }
        Ok(MacroDef { name, rules, broken: false })
    }

    /// Match `args` (the tokens inside the invocation's delimiters) against the
    /// rules and transcribe the first matching rule.
    #[allow(clippy::too_many_arguments)]
    pub fn expand(
        &self,
        args: &[Token],
        close: &Token,
        site: Pos,
        depth: u16,
        fresh: u32,
        parse: &mut dyn FnMut(Frag, &[Token]) -> Option<usize>,
    ) -> PResult<Vec<Token>> {
        if self.broken {
            return Ok(vec![]);
        }
        let mut furthest = 0usize;
        for rule in &self.rules {
            let mut cx = Cx { toks: args, parse: &mut *parse, furthest: 0 };
            let mut found: Option<Binds> = None;
            cx.m(&rule.matcher, 0, args.len(), Binds::new(), &mut |e, b, cx| {
                if e == cx.toks.len() {
                    found = Some(b);
                    true
                } else {
                    cx.furthest = cx.furthest.max(e);
                    false
                }
            });
            furthest = furthest.max(cx.furthest);
            if let Some(b) = found {
                let mut out = Vec::new();
                let g = depth + 1;
                transcribe(&rule.body, &b, &mut Vec::new(), &mut out, site, g)?;
                hygiene(&mut out, g, fresh);
                return Ok(out);
            }
        }
        if furthest < args.len() {
            let t = &args[furthest];
            return err(format!("no rules expected `{}`", tok_str(&t.tok)), t);
        }
        err("unexpected end of macro invocation", close)
    }
}

fn parse_matcher(toks: &[Token]) -> PResult<Vec<M>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if t.tok == Tok::Punct("$") {
            match toks.get(i + 1).map(|x| &x.tok) {
                Some(Tok::Ident(name)) => {
                    if toks.get(i + 2).map(|x| &x.tok) != Some(&Tok::Punct(":")) {
                        return err(format!("missing fragment specifier for `${}`", name), t);
                    }
                    let kind = match toks.get(i + 3) {
                        Some(Token { tok: Tok::Ident(k), .. }) => k.clone(),
                        _ => return err(format!("missing fragment specifier for `${}`", name), t),
                    };
                    let frag = match Frag::from_name(&kind) {
                        Some(f) => f,
                        None => return err(format!("invalid fragment specifier `{}`", kind), t),
                    };
                    out.push(M::Var(name.clone(), frag));
                    i += 4;
                }
                Some(Tok::Punct("(")) => {
                    let j = group_end(toks, i + 1).ok_or_else(|| Diag::new("H001", "unclosed `(`", t.orig))?;
                    let inner = parse_matcher(&toks[i + 2..j])?;
                    let (sep, op, n) = rep_tail(toks, j + 1, t)?;
                    out.push(M::Rep(inner, sep.map(|s| s.tok), op));
                    i = j + 1 + n;
                }
                _ => return err("expected a macro variable or `$(...)` after `$`", t),
            }
        } else if is_open(&t.tok) {
            let j = group_end(toks, i).ok_or_else(|| Diag::new("H001", "unclosed delimiter", t.orig))?;
            let open = match t.tok {
                Tok::Punct(p) => p,
                _ => unreachable!(),
            };
            out.push(M::Group(open, parse_matcher(&toks[i + 1..j])?));
            i = j + 1;
        } else {
            out.push(M::Tok(t.tok.clone()));
            i += 1;
        }
    }
    Ok(out)
}

/// `sep? op` after a repetition group at `toks[i..]`: (separator, op, tokens used).
fn rep_tail(toks: &[Token], i: usize, at: &Token) -> PResult<(Option<Token>, char, usize)> {
    let op_of = |t: Option<&Token>| match t.map(|x| &x.tok) {
        Some(Tok::Punct("*")) => Some('*'),
        Some(Tok::Punct("+")) => Some('+'),
        Some(Tok::Punct("?")) => Some('?'),
        _ => None,
    };
    if let Some(op) = op_of(toks.get(i)) {
        return Ok((None, op, 1));
    }
    match (toks.get(i), op_of(toks.get(i + 1))) {
        (Some(s), Some(op)) if !is_open(&s.tok) && !is_close(&s.tok) && op != '?' => Ok((Some(s.clone()), op, 2)),
        _ => err("expected one of: `*`, `+`, or `?` after a repetition", toks.get(i).unwrap_or(at)),
    }
}

fn parse_trans(toks: &[Token]) -> PResult<Vec<T>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if t.tok == Tok::Punct("$") {
            match toks.get(i + 1).map(|x| &x.tok) {
                Some(Tok::Ident(name)) if name == "crate" => {
                    out.push(T::Crate(toks[i + 1].clone()));
                    i += 2;
                }
                Some(Tok::Ident(name)) => {
                    out.push(T::Var(name.clone(), toks[i + 1].clone()));
                    i += 2;
                }
                Some(Tok::Punct("(")) => {
                    let j = group_end(toks, i + 1).ok_or_else(|| Diag::new("H001", "unclosed `(`", t.orig))?;
                    let inner = parse_trans(&toks[i + 2..j])?;
                    let (sep, op, n) = rep_tail(toks, j + 1, t)?;
                    out.push(T::Rep(inner, sep, op, toks[i + 1].orig));
                    i = j + 1 + n;
                }
                _ => {
                    out.push(T::Tok(t.clone()));
                    i += 1;
                }
            }
        } else if is_open(&t.tok) {
            let j = group_end(toks, i).ok_or_else(|| Diag::new("H001", "unclosed delimiter", t.orig))?;
            out.push(T::Group(t.clone(), parse_trans(&toks[i + 1..j])?, toks[j].clone()));
            i = j + 1;
        } else {
            out.push(T::Tok(t.clone()));
            i += 1;
        }
    }
    Ok(out)
}

/// Matching state: the invocation's tokens and the fragment parser.
struct Cx<'a> {
    toks: &'a [Token],
    parse: &'a mut dyn FnMut(Frag, &[Token]) -> Option<usize>,
    /// furthest token index a rule failed at (for "no rules expected")
    furthest: usize,
}

type Cont<'k, 'a> = dyn FnMut(usize, Binds, &mut Cx<'a>) -> bool + 'k;

impl<'a> Cx<'a> {
    fn fail(&mut self, i: usize) -> bool {
        self.furthest = self.furthest.max(i);
        false
    }

    /// Match `ms` from `i` (not past `lim`); `k` gets each end position and the
    /// bindings, and returns whether the whole match succeeded.
    fn m(&mut self, ms: &[M], i: usize, lim: usize, b: Binds, k: &mut Cont<'_, 'a>) -> bool {
        let Some(first) = ms.first() else {
            return k(i, b, self);
        };
        let rest = &ms[1..];
        match first {
            M::Tok(t) => {
                if i < lim && &self.toks[i].tok == t {
                    self.m(rest, i + 1, lim, b, k)
                } else {
                    self.fail(i)
                }
            }
            M::Group(open, inner) => {
                if i >= lim || self.toks[i].tok != Tok::Punct(open) {
                    return self.fail(i);
                }
                let j = match group_end(self.toks, i) {
                    Some(j) if j < lim => j,
                    _ => return self.fail(i),
                };
                self.m(inner, i + 1, j, b, &mut |e, b2, cx: &mut Cx<'a>| {
                    if e != j {
                        return cx.fail(e);
                    }
                    cx.m(rest, j + 1, lim, b2, k)
                })
            }
            M::Var(name, frag) => {
                if i >= lim {
                    return self.fail(i);
                }
                let n = match (self.parse)(*frag, &self.toks[i..lim]) {
                    Some(n) if n > 0 || *frag == Frag::Vis => n,
                    _ => return self.fail(i),
                };
                let mut b = b;
                b.insert(name.clone(), Bind::One(self.toks[i..i + n].to_vec(), *frag));
                self.m(rest, i + n, lim, b, k)
            }
            M::Rep(inner, sep, op) => {
                let mut names = Vec::new();
                var_names(inner, &mut names);
                self.rep(inner, sep.as_ref(), *op, &names, rest, i, lim, Vec::new(), b, k)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rep(
        &mut self,
        inner: &[M],
        sep: Option<&Tok>,
        op: char,
        names: &[String],
        rest: &[M],
        i: usize,
        lim: usize,
        iters: Vec<Binds>,
        base: Binds,
        k: &mut Cont<'_, 'a>,
    ) -> bool {
        // one more iteration first (repetitions are greedy)
        if !(op == '?' && !iters.is_empty()) {
            let mut j = i;
            let sep_ok = match (sep, iters.is_empty()) {
                (Some(s), false) => {
                    if j < lim && &self.toks[j].tok == s {
                        j += 1;
                        true
                    } else {
                        false
                    }
                }
                _ => true,
            };
            if sep_ok
                && self.m(inner, j, lim, Binds::new(), &mut |e, ib, cx: &mut Cx<'a>| {
                    if e == j {
                        return false;
                    }
                    let mut it = iters.clone();
                    it.push(ib);
                    cx.rep(inner, sep, op, names, rest, e, lim, it, base.clone(), k)
                })
            {
                return true;
            }
        }
        if op == '+' && iters.is_empty() {
            return self.fail(i);
        }
        let mut b = base;
        for n in names {
            let seq = iters.iter().map(|x| x.get(n).cloned().unwrap_or(Bind::Seq(vec![]))).collect();
            b.insert(n.clone(), Bind::Seq(seq));
        }
        self.m(rest, i, lim, b, k)
    }
}

fn var_names(ms: &[M], out: &mut Vec<String>) {
    for m in ms {
        match m {
            M::Var(n, _) => out.push(n.clone()),
            M::Group(_, inner) | M::Rep(inner, _, _) => var_names(inner, out),
            M::Tok(_) => {}
        }
    }
}

fn trans_vars(ts: &[T], out: &mut Vec<(String, Pos)>) {
    for t in ts {
        match t {
            T::Var(n, tok) => out.push((n.clone(), tok.orig)),
            T::Group(_, inner, _) | T::Rep(inner, _, _, _) => trans_vars(inner, out),
            T::Tok(_) | T::Crate(_) => {}
        }
    }
}

/// A body token of this expansion: where it is written, with the invocation
/// site for panics, marked with the depth.
fn body_tok(t: &Token, site: Pos, g: u16) -> Token {
    Token { tok: t.tok.clone(), pos: at(t.orig, site), gen: g, orig: t.orig }
}

/// Position `orig` in a body expanded at `site` (a runtime position).
fn at(orig: Pos, site: Pos) -> Pos {
    Pos { site: Some((site.line, site.col, site.file)), ..orig }
}

/// The binding of `name` at repetition indices `idx` (a non-repeating variable
/// stays the same at every depth).
fn lookup<'b>(b: &'b Bind, idx: &[usize]) -> Option<&'b Bind> {
    let mut cur = b;
    for &k in idx {
        match cur {
            Bind::Seq(v) => cur = v.get(k)?,
            Bind::One(..) => break,
        }
    }
    Some(cur)
}

fn transcribe(ts: &[T], b: &Binds, idx: &mut Vec<usize>, out: &mut Vec<Token>, site: Pos, g: u16) -> PResult<()> {
    for t in ts {
        match t {
            T::Tok(tok) => out.push(body_tok(tok, site, g)),
            T::Crate(tok) => out.push(Token { tok: Tok::Ident("crate".into()), pos: at(tok.orig, site), gen: g, orig: tok.orig }),
            T::Group(o, inner, c) => {
                out.push(body_tok(o, site, g));
                transcribe(inner, b, idx, out, site, g)?;
                out.push(body_tok(c, site, g));
            }
            T::Var(name, tok) => match b.get(name).and_then(|x| lookup(x, idx)) {
                Some(Bind::One(toks, frag)) => {
                    // an `expr` fragment is one expression: `$e * 2` with `1 + 1` is 4
                    let wrap = *frag == Frag::Expr && toks.len() > 1;
                    if wrap {
                        out.push(Token { tok: Tok::Punct("("), pos: at(tok.orig, site), gen: g, orig: tok.orig });
                    }
                    out.extend(toks.iter().cloned());
                    if wrap {
                        out.push(Token { tok: Tok::Punct(")"), pos: at(tok.orig, site), gen: g, orig: tok.orig });
                    }
                }
                Some(Bind::Seq(_)) => {
                    return Err(Diag::new("H001", format!("variable `{}` is still repeating at this depth", name), tok.orig));
                }
                None => {
                    if b.contains_key(name) {
                        return Err(Diag::new("H001", format!("variable `{}` is still repeating at this depth", name), tok.orig));
                    }
                    // not a macro variable: `$name` stays as written
                    out.push(Token { tok: Tok::Punct("$"), pos: at(tok.orig, site), gen: g, orig: tok.orig });
                    out.push(body_tok(tok, site, g));
                }
            },
            T::Rep(inner, sep, _op, pos) => {
                let mut vars = Vec::new();
                trans_vars(inner, &mut vars);
                let mut count: Option<(usize, String)> = None;
                for (v, _) in &vars {
                    if let Some(Bind::Seq(s)) = b.get(v).and_then(|x| lookup(x, idx)) {
                        match &count {
                            Some((n, w)) if *n != s.len() => {
                                return Err(Diag::new(
                                    "H001",
                                    format!("meta-variable `{}` repeats {} times, but `{}` repeats {} times", w, n, v, s.len()),
                                    *pos,
                                ));
                            }
                            None => count = Some((s.len(), v.clone())),
                            _ => {}
                        }
                    }
                }
                let n = match count {
                    Some((n, _)) => n,
                    None => {
                        return Err(Diag::new(
                            "H001",
                            "attempted to repeat an expression containing no syntax variables matched as repeating at this depth",
                            *pos,
                        ))
                    }
                };
                for k in 0..n {
                    if k > 0 {
                        if let Some(s) = sep {
                            out.push(body_tok(s, site, g));
                        }
                    }
                    idx.push(k);
                    transcribe(inner, b, idx, out, site, g)?;
                    idx.pop();
                }
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ hygiene

const NOT_BINDERS: &[&str] = &["mut", "ref", "_", "true", "false", "self", "Self", "crate", "super", "box", "in", "if"];

const FORMAT_MACROS: &[&str] = &[
    "println",
    "print",
    "eprintln",
    "eprint",
    "format",
    "panic",
    "write",
    "writeln",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "unreachable",
    "todo",
    "unimplemented",
];

fn is_p(t: Option<&Token>, p: &str) -> bool {
    matches!(t.map(|x| &x.tok), Some(Tok::Punct(q)) if *q == p)
}

/// For each token: index of the `{` that encloses it directly, if that group is
/// a struct literal or struct pattern (`Name { .. }`).
fn struct_groups(toks: &[Token]) -> Vec<bool> {
    let mut stack: Vec<bool> = Vec::new();
    let mut out = Vec::with_capacity(toks.len());
    for (i, t) in toks.iter().enumerate() {
        if is_close(&t.tok) {
            stack.pop();
        }
        out.push(stack.last().cloned().unwrap_or(false));
        if is_open(&t.tok) {
            let s = t.tok == Tok::Punct("{")
                && i > 0
                && matches!(&toks[i - 1].tok, Tok::Ident(n) if n.chars().next().map(|c| c.is_uppercase()).unwrap_or(false));
            stack.push(s);
        }
    }
    out
}

/// Rename the locals the body of this expansion binds (tokens with `gen == g`).
fn hygiene(toks: &mut Vec<Token>, g: u16, fresh: u32) {
    let body = |t: &Token| t.gen == g;
    let in_struct = struct_groups(toks);
    let mut binders: HashSet<String> = HashSet::new();
    let binder_at = |k: usize, toks: &[Token]| -> Option<String> {
        let t = &toks[k];
        let Tok::Ident(n) = &t.tok else { return None };
        if !body(t) || NOT_BINDERS.contains(&n.as_str()) {
            return None;
        }
        let c = n.chars().next()?;
        if !(c.is_lowercase() || c == '_') {
            return None;
        }
        let next = toks.get(k + 1);
        if is_p(next, "(") || is_p(next, "{") || is_p(next, "::") || is_p(next, "!") || (k > 0 && is_p(toks.get(k - 1), "::")) {
            return None;
        }
        if is_p(next, ":") && in_struct[k] {
            return None; // `Name { field: pat }`
        }
        Some(n.clone())
    };
    // scan a pattern region [a, b) at bracket depth 0 for binders
    let collect = |a: usize, b: usize, toks: &[Token], out: &mut HashSet<String>, skip_types: bool| {
        let mut k = a;
        let mut depth = 0i32;
        let mut in_ty = false;
        while k < b {
            let t = &toks[k].tok;
            if is_open(t) {
                depth += 1;
            } else if is_close(t) {
                depth -= 1;
            }
            if skip_types {
                if depth == 0 && *t == Tok::Punct(":") {
                    in_ty = true;
                } else if depth == 0 && *t == Tok::Punct(",") {
                    in_ty = false;
                }
            }
            if !in_ty {
                if let Some(n) = binder_at(k, toks) {
                    out.insert(n);
                }
            }
            k += 1;
        }
    };
    // end of a pattern region: first token at depth 0 in `stops`
    let region_end = |a: usize, toks: &[Token], stops: &[&str]| -> usize {
        let mut depth = 0i32;
        let mut k = a;
        while k < toks.len() {
            let t = &toks[k].tok;
            if depth == 0 {
                let hit = match t {
                    Tok::Punct(p) => stops.contains(p),
                    Tok::Ident(s) => stops.contains(&s.as_str()),
                    _ => false,
                };
                if hit || is_close(t) {
                    return k;
                }
            }
            if is_open(t) {
                depth += 1;
            } else if is_close(t) {
                depth -= 1;
            }
            k += 1;
        }
        k
    };
    for i in 0..toks.len() {
        if !body(&toks[i]) {
            continue;
        }
        match &toks[i].tok {
            Tok::Ident(s) if s == "let" => {
                let e = region_end(i + 1, toks, &["=", ":", ";", "else"]);
                collect(i + 1, e, toks, &mut binders, false);
            }
            Tok::Ident(s) if s == "for" => {
                let e = region_end(i + 1, toks, &["in"]);
                collect(i + 1, e, toks, &mut binders, false);
            }
            Tok::Punct("|") => {
                let prev = if i > 0 { Some(&toks[i - 1]) } else { None };
                let expr_start = match prev.map(|t| &t.tok) {
                    None => true,
                    Some(Tok::Punct(p)) => matches!(*p, "(" | "," | "=" | "{" | ";" | "=>" | "[" | "+=" | "-=" | "*=" | "/="),
                    Some(Tok::Ident(s)) => s == "move" || s == "return",
                    _ => false,
                };
                if expr_start {
                    let e = region_end(i + 1, toks, &["|"]);
                    collect(i + 1, e, toks, &mut binders, true);
                }
            }
            Tok::Ident(s) if s == "match" => {
                // arms of the first `{` group at depth 0 after the scrutinee
                let mut k = i + 1;
                let mut depth = 0i32;
                while k < toks.len() {
                    let t = &toks[k].tok;
                    if depth == 0 && *t == Tok::Punct("{") {
                        break;
                    }
                    if is_open(t) {
                        depth += 1;
                    } else if is_close(t) {
                        depth -= 1;
                    }
                    k += 1;
                }
                let Some(end) = group_end(toks, k) else { continue };
                let mut a = k + 1;
                while a < end {
                    let pe = region_end(a, toks, &["=>", "if"]);
                    collect(a, pe, toks, &mut binders, false);
                    // skip the guard and `=>`, then the arm body
                    let mut b = region_end(pe, toks, &["=>"]);
                    if b >= end {
                        break;
                    }
                    b += 1;
                    if is_p(toks.get(b), "{") {
                        b = group_end(toks, b).map(|x| x + 1).unwrap_or(end);
                        if is_p(toks.get(b), ",") {
                            b += 1;
                        }
                    } else {
                        b = region_end(b, toks, &[","]);
                        if is_p(toks.get(b), ",") {
                            b += 1;
                        }
                    }
                    a = b;
                }
            }
            _ => {}
        }
    }
    if binders.is_empty() {
        return;
    }
    let suffix = format!("{}{}", HYGIENE_MARK, fresh);
    let mut out = Vec::with_capacity(toks.len());
    for k in 0..toks.len() {
        let t = &toks[k];
        let rename = match &t.tok {
            Tok::Ident(n) if body(t) && binders.contains(n) => {
                let prev = if k > 0 { toks.get(k - 1) } else { None };
                let next = toks.get(k + 1);
                !(is_p(prev, ".") || is_p(prev, "::") || is_p(next, "::") || is_p(next, "!") || (is_p(next, ":") && in_struct[k]))
            }
            _ => false,
        };
        if !rename {
            if let (Tok::Str(s), true) = (&t.tok, body(t)) {
                if in_format_macro(toks, k) {
                    let mut t2 = t.clone();
                    t2.tok = Tok::Str(rename_fmt(s, &binders, &suffix));
                    out.push(t2);
                    continue;
                }
            }
            out.push(t.clone());
            continue;
        }
        let Tok::Ident(n) = &t.tok else { unreachable!() };
        let renamed = Token { tok: Tok::Ident(format!("{}{}", n, suffix)), ..t.clone() };
        let prev = if k > 0 { toks.get(k - 1) } else { None };
        let next = toks.get(k + 1);
        if in_struct[k] && (is_p(prev, "{") || is_p(prev, ",")) && (is_p(next, ",") || is_p(next, "}")) {
            // shorthand `Name { x }`: the field keeps its name
            out.push(t.clone());
            out.push(Token { tok: Tok::Punct(":"), ..t.clone() });
        }
        out.push(renamed);
    }
    *toks = out;
}

/// Is `toks[k]` (a string) the format string of a format macro?
fn in_format_macro(toks: &[Token], k: usize) -> bool {
    let mut depth = 0i32;
    let mut j = k;
    while j > 0 {
        j -= 1;
        let t = &toks[j].tok;
        if is_close(t) {
            depth += 1;
        } else if is_open(t) {
            if depth == 0 {
                return j >= 2
                    && is_p(toks.get(j - 1), "!")
                    && matches!(&toks[j - 2].tok, Tok::Ident(n) if FORMAT_MACROS.contains(&n.as_str()));
            }
            depth -= 1;
        }
    }
    false
}

/// `{name}` / `{name:..}` arguments of a format string that name renamed locals.
fn rename_fmt(s: &str, binders: &HashSet<String>, suffix: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '{' && i + 1 < cs.len() && cs[i + 1] == '{' {
            out.push_str("{{");
            i += 2;
            continue;
        }
        if cs[i] == '{' {
            let mut j = i + 1;
            while j < cs.len() && cs[j] != '}' && cs[j] != ':' {
                j += 1;
            }
            let name: String = cs[i + 1..j].iter().collect();
            out.push('{');
            out.push_str(&name);
            if binders.contains(&name) {
                out.push_str(suffix);
            }
            i = j;
            continue;
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

/// Remove hygiene marks from a message (`tmp′3` -> `tmp`).
pub fn strip_marks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == HYGIENE_MARK {
            while it.peek().map(|d| d.is_ascii_digit()).unwrap_or(false) {
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_stripped() {
        assert_eq!(strip_marks("cannot find value `tmp′12` here"), "cannot find value `tmp` here");
    }
}
