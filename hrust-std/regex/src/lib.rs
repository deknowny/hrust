// regex battery: a subset of the regex crate's API written in the hrust
// subset. Patterns compile to a Thompson NFA run by a Pike VM: time is linear
// in the haystack (no backtracking), matching is leftmost-first like the regex
// crate, and iteration skips an empty match at the end of the previous match
// (regex 1.9+). Syntax: literals, `.`, classes `[a-z\d]`, `[^..]`, `\d \w \s`
// (and negations), `\b \B ^ $ \A \z`, groups `(..)`, `(?:..)`, `(?P<n>..)`,
// `(?<n>..)`, flags `(?i) (?m) (?s)` and `(?i:..)`, alternation, `* + ? {n}
// {n,} {n,m}` and their lazy forms, escapes `\n \t \r \x7F \x{..} \u{..}` and
// escaped punctuation. Not in v0: `\p{..}`, POSIX and nested classes, `(?x)`.

use std::fmt;
use std::ops::Index;

// ------------------------------------------------------------------ errors

#[derive(Clone, PartialEq)]
pub enum Error {
    Syntax(String),
    CompiledTooBig(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Syntax(s) => f.write_str(s),
            Error::CompiledTooBig(n) => write!(f, "Compiled regex exceeds size limit of {} bytes.", n),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Syntax(s) => {
                let bar = "~".repeat(79);
                write!(f, "Syntax(\n{}\n{}\n{}\n)", bar, s, bar)
            }
            Error::CompiledTooBig(n) => write!(f, "CompiledTooBig({})", n),
        }
    }
}

/// `regex parse error:` with the pattern and carets under the spans (char offsets).
fn syntax_error(pattern: &str, spans: &[(usize, usize)], msg: &str) -> Error {
    let mut marks = String::new();
    let mut col = 0;
    for &(s, e) in spans {
        while col < s {
            marks.push(' ');
            col += 1;
        }
        let w = if e > s { e - s } else { 1 };
        for _ in 0..w {
            marks.push('^');
        }
        col += w;
    }
    Error::Syntax(format!("regex parse error:\n    {}\n    {}\nerror: {}", pattern, marks, msg))
}

// ------------------------------------------------------------------ syntax tree

#[derive(Clone)]
enum Node {
    Empty,
    Lit(char),
    /// ranges, Perl classes (0 `\d`, 1 `\w`, 2 `\s`; negated), negated
    Class(Vec<(char, char)>, Vec<(u8, bool)>, bool),
    /// `.`: with (?s) also `\n`
    Any(bool),
    /// 0 `^`/`\A`, 1 `$`/`\z`, 2 line start, 3 line end, 4 `\b`, 5 `\B`
    Assert(u8),
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    /// node, min, max, greedy
    Repeat(Box<Node>, u32, Option<u32>, bool),
}

#[derive(Clone, Copy)]
struct Flags {
    i: bool,
    m: bool,
    s: bool,
}

struct Parser {
    pat: String,
    cs: Vec<char>,
    i: usize,
    groups: usize,
    names: Vec<(String, usize, usize)>,
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `\d`, `\w`, `\s` (Unicode-aware, as in the regex crate).
fn perl_has(k: u8, c: char) -> bool {
    match k {
        0 => c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric()),
        1 => c.is_alphanumeric() || c == '_',
        _ => c.is_whitespace(),
    }
}

/// Add the other-case forms of the chars in `ranges` (simple case folding;
/// ranges of more than 1000 chars are kept as they are).
fn fold_ranges(ranges: &[(char, char)]) -> Vec<(char, char)> {
    let mut out: Vec<(char, char)> = ranges.to_vec();
    for &(a, b) in ranges {
        let (lo, hi) = (a as u32, b as u32);
        if hi - lo > 1000 {
            continue;
        }
        for u in lo..=hi {
            if let Some(c) = char::from_u32(u) {
                for x in c.to_lowercase().chain(c.to_uppercase()) {
                    if x != c {
                        out.push((x, x));
                    }
                }
            }
        }
    }
    out
}

fn is_meta_escape(c: char) -> bool {
    c.is_ascii_punctuation() || c == ' '
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }
    fn eof(&self) -> bool {
        self.i >= self.cs.len()
    }
    fn err(&self, s: usize, e: usize, msg: &str) -> Error {
        syntax_error(&self.pat, &[(s, e)], msg)
    }

    fn parse_alt(&mut self, flags: &mut Flags, depth: u32) -> Result<Node, Error> {
        let mut branches = Vec::new();
        let mut cur: Vec<Node> = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some('|') => {
                    self.i += 1;
                    branches.push(concat(std::mem::take(&mut cur)));
                }
                Some(')') => {
                    if depth == 0 {
                        return Err(self.err(self.i, self.i + 1, "unopened group"));
                    }
                    break;
                }
                Some(_) => {
                    let start = self.i;
                    let atom = self.parse_atom(flags, depth)?;
                    let atom = match atom {
                        Some(a) => a,
                        None => continue,
                    };
                    let rep = self.parse_repeat(atom, start)?;
                    cur.push(rep);
                }
            }
        }
        branches.push(concat(cur));
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    /// One atom; `None` for a flag group `(?i)` that only changes the flags.
    fn parse_atom(&mut self, flags: &mut Flags, depth: u32) -> Result<Option<Node>, Error> {
        let start = self.i;
        let c = self.cs[self.i];
        self.i += 1;
        Ok(Some(match c {
            '.' => Node::Any(flags.s),
            '^' => Node::Assert(if flags.m { 2 } else { 0 }),
            '$' => Node::Assert(if flags.m { 3 } else { 1 }),
            '*' | '+' | '?' => return Err(self.err(start, start + 1, "repetition operator missing expression")),
            '{' => {
                if self.counted_ahead() {
                    return Err(self.err(start, start + 1, "repetition operator missing expression"));
                }
                self.lit(c, flags)
            }
            '[' => self.parse_class(start, flags)?,
            '\\' => self.parse_escape(start, flags)?,
            '(' => return self.parse_group(start, flags, depth),
            c => self.lit(c, flags),
        }))
    }

    fn lit(&self, c: char, flags: &Flags) -> Node {
        if flags.i {
            let f = fold_ranges(&[(c, c)]);
            if f.len() > 1 {
                return Node::Class(f, vec![], false);
            }
        }
        Node::Lit(c)
    }

    fn class(&self, ranges: Vec<(char, char)>, perls: Vec<(u8, bool)>, neg: bool, flags: &Flags) -> Node {
        if flags.i {
            Node::Class(fold_ranges(&ranges), perls, neg)
        } else {
            Node::Class(ranges, perls, neg)
        }
    }

    /// Is the text after `{` a counted repetition `n}`, `n,}` or `n,m}`?
    fn counted_ahead(&self) -> bool {
        let mut k = self.i;
        let mut digits = 0;
        while k < self.cs.len() && self.cs[k].is_ascii_digit() {
            k += 1;
            digits += 1;
        }
        digits > 0 && k < self.cs.len() && (self.cs[k] == '}' || self.cs[k] == ',')
    }

    fn parse_group(&mut self, start: usize, flags: &mut Flags, depth: u32) -> Result<Option<Node>, Error> {
        let mut index = None;
        let mut inner = *flags;
        if self.peek() == Some('?') {
            self.i += 1;
            let named = if self.peek() == Some('P') && self.cs.get(self.i + 1) == Some(&'<') {
                self.i += 2;
                true
            } else if self.peek() == Some('<') {
                self.i += 1;
                true
            } else {
                false
            };
            if named {
                let ns = self.i;
                while let Some(c) = self.peek() {
                    if c == '>' {
                        break;
                    }
                    self.i += 1;
                }
                if self.eof() {
                    return Err(self.err(ns, ns + 1, "unclosed capture group name"));
                }
                let name: String = self.cs[ns..self.i].iter().collect();
                let valid = !name.is_empty()
                    && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '[' || c == ']')
                    && !name.starts_with(|c: char| c.is_ascii_digit());
                if !valid {
                    return Err(self.err(ns, self.i, "invalid capture group character"));
                }
                if let Some(prev) = self.names.iter().find(|n| n.0 == name) {
                    let first = (prev.1, prev.2);
                    return Err(syntax_error(&self.pat, &[first, (ns, self.i)], "duplicate capture group name"));
                }
                self.names.push((name, ns, self.i));
                self.i += 1;
                self.groups += 1;
                index = Some(self.groups);
            } else {
                // flags: `(?i)`, `(?i-s:...)`, `(?:...)`
                let mut on = true;
                loop {
                    match self.peek() {
                        Some('i') => inner.i = on,
                        Some('m') => inner.m = on,
                        Some('s') => inner.s = on,
                        Some('-') => on = false,
                        Some(':') => {
                            self.i += 1;
                            break;
                        }
                        Some(')') => {
                            self.i += 1;
                            *flags = inner;
                            return Ok(None);
                        }
                        Some(_) => return Err(self.err(self.i, self.i + 1, "unrecognized flag")),
                        None => return Err(self.err(start, start + 1, "unclosed group")),
                    }
                    self.i += 1;
                }
            }
        } else {
            self.groups += 1;
            index = Some(self.groups);
        }
        let node = self.parse_alt(&mut inner, depth + 1)?;
        if self.peek() != Some(')') {
            return Err(self.err(start, start + 1, "unclosed group"));
        }
        self.i += 1;
        Ok(Some(Node::Group(Box::new(node), index)))
    }

    fn parse_repeat(&mut self, atom: Node, atom_start: usize) -> Result<Node, Error> {
        let mut node = atom;
        loop {
            let (min, max) = match self.peek() {
                Some('*') => {
                    self.i += 1;
                    (0, None)
                }
                Some('+') => {
                    self.i += 1;
                    (1, None)
                }
                Some('?') => {
                    self.i += 1;
                    (0, Some(1))
                }
                Some('{') if self.cs.get(self.i + 1).is_some_and(|c| c.is_ascii_digit()) => {
                    let s = self.i;
                    self.i += 1;
                    let a = self.number(s)?;
                    let b = if self.peek() == Some(',') {
                        self.i += 1;
                        if self.peek() == Some('}') {
                            None
                        } else {
                            Some(self.number(s)?)
                        }
                    } else {
                        Some(a)
                    };
                    if self.peek() != Some('}') {
                        return Err(self.err(s, self.i, "unclosed counted repetition"));
                    }
                    self.i += 1;
                    if let Some(b) = b {
                        if a > b {
                            return Err(self.err(s, self.i, "invalid repetition count range, the start must be <= the end"));
                        }
                    }
                    (a, b)
                }
                _ => return Ok(node),
            };
            let greedy = if self.peek() == Some('?') {
                self.i += 1;
                false
            } else {
                true
            };
            let _ = atom_start;
            node = Node::Repeat(Box::new(node), min, max, greedy);
        }
    }

    fn number(&mut self, s: usize) -> Result<u32, Error> {
        let ns = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let text: String = self.cs[ns..self.i].iter().collect();
        match text.parse::<u32>() {
            Ok(n) => Ok(n),
            _ => Err(self.err(s, self.i, "repetition quantifier expects a valid decimal")),
        }
    }

    /// After `\`: an escape outside a class.
    fn parse_escape(&mut self, start: usize, flags: &Flags) -> Result<Node, Error> {
        let c = match self.peek() {
            Some(c) => c,
            None => return Err(self.err(start, start + 1, "incomplete escape sequence, reached end of pattern prematurely")),
        };
        self.i += 1;
        Ok(match c {
            'd' => Node::Class(vec![], vec![(0, false)], false),
            'D' => Node::Class(vec![], vec![(0, false)], true),
            'w' => Node::Class(vec![], vec![(1, false)], false),
            'W' => Node::Class(vec![], vec![(1, false)], true),
            's' => Node::Class(vec![], vec![(2, false)], false),
            'S' => Node::Class(vec![], vec![(2, false)], true),
            'b' => Node::Assert(4),
            'B' => Node::Assert(5),
            'A' => Node::Assert(0),
            'z' => Node::Assert(1),
            _ => {
                let ch = self.escape_char(c, start)?;
                self.lit(ch, flags)
            }
        })
    }

    /// The char of a literal escape `\n`, `\x41`, `\.`, ...
    fn escape_char(&mut self, c: char, start: usize) -> Result<char, Error> {
        Ok(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'f' => '\u{c}',
            'v' => '\u{b}',
            'a' => '\u{7}',
            'x' | 'u' | 'U' => {
                let digits = match c {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let text: String = if self.peek() == Some('{') {
                    self.i += 1;
                    let s = self.i;
                    while self.peek().is_some_and(|d| d != '}') {
                        self.i += 1;
                    }
                    if self.eof() {
                        return Err(self.err(start, self.i, "hexadecimal literal is not closed"));
                    }
                    let t: String = self.cs[s..self.i].iter().collect();
                    self.i += 1;
                    t
                } else {
                    let s = self.i;
                    for _ in 0..digits {
                        if self.peek().is_some_and(|d| d.is_ascii_hexdigit()) {
                            self.i += 1;
                        } else {
                            return Err(self.err(start, self.i + 1, "invalid hexadecimal digit"));
                        }
                    }
                    self.cs[s..self.i].iter().collect()
                };
                match u32::from_str_radix(&text, 16).ok().and_then(char::from_u32) {
                    Some(ch) => ch,
                    None => return Err(self.err(start, self.i, "hexadecimal literal is not a Unicode scalar value")),
                }
            }
            c if is_meta_escape(c) => c,
            _ => return Err(self.err(start, self.i, "unrecognized escape sequence")),
        })
    }

    fn parse_class(&mut self, start: usize, flags: &Flags) -> Result<Node, Error> {
        let mut neg = false;
        if self.peek() == Some('^') {
            self.i += 1;
            neg = true;
        }
        let mut ranges: Vec<(char, char)> = Vec::new();
        let mut perls: Vec<(u8, bool)> = Vec::new();
        let mut first = true;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.err(start, start + 1, "unclosed character class")),
            };
            if c == ']' && !first {
                self.i += 1;
                break;
            }
            first = false;
            let lo_start = self.i;
            self.i += 1;
            let lo = if c == '\\' {
                let e = match self.peek() {
                    Some(e) => e,
                    None => return Err(self.err(start, start + 1, "unclosed character class")),
                };
                self.i += 1;
                match e {
                    'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
                        let k = match e {
                            'd' | 'D' => 0,
                            'w' | 'W' => 1,
                            _ => 2,
                        };
                        perls.push((k, e.is_ascii_uppercase()));
                        continue;
                    }
                    _ => self.escape_char(e, lo_start)?,
                }
            } else {
                c
            };
            // a range `lo-hi` (a `-` before `]` is literal)
            if self.peek() == Some('-') && self.cs.get(self.i + 1).is_some_and(|x| *x != ']') {
                self.i += 1;
                let hs = self.i;
                let h = self.cs[self.i];
                self.i += 1;
                let hi = if h == '\\' {
                    let e = match self.peek() {
                        Some(e) => e,
                        None => return Err(self.err(start, start + 1, "unclosed character class")),
                    };
                    self.i += 1;
                    self.escape_char(e, hs)?
                } else {
                    h
                };
                if lo > hi {
                    return Err(self.err(lo_start, self.i, "invalid character class range, the start must be <= the end"));
                }
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        Ok(self.class(ranges, perls, neg, flags))
    }
}

fn concat(mut v: Vec<Node>) -> Node {
    match v.len() {
        0 => Node::Empty,
        1 => v.pop().unwrap(),
        _ => Node::Concat(v),
    }
}

// ------------------------------------------------------------------ program

#[derive(Clone)]
enum Inst {
    Char(char),
    /// index into `classes`
    Class(usize),
    Any(bool),
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    Assert(u8),
    Match,
}

struct Compiler {
    prog: Vec<Inst>,
    classes: Vec<ClassSet>,
}

#[derive(Clone)]
struct ClassSet {
    ranges: Vec<(char, char)>,
    perls: Vec<(u8, bool)>,
    neg: bool,
}

impl Compiler {
    fn emit(&mut self, i: Inst) -> usize {
        self.prog.push(i);
        self.prog.len() - 1
    }

    fn node(&mut self, n: &Node) -> Result<(), Error> {
        if self.prog.len() > 200000 {
            return Err(Error::CompiledTooBig(10485760));
        }
        match n {
            Node::Empty => {}
            Node::Lit(c) => {
                self.emit(Inst::Char(*c));
            }
            Node::Class(r, p, neg) => {
                self.classes.push(ClassSet { ranges: r.clone(), perls: p.clone(), neg: *neg });
                let k = self.classes.len() - 1;
                self.emit(Inst::Class(k));
            }
            Node::Any(nl) => {
                self.emit(Inst::Any(*nl));
            }
            Node::Assert(a) => {
                self.emit(Inst::Assert(*a));
            }
            Node::Group(inner, idx) => match idx {
                Some(i) => {
                    self.emit(Inst::Save(2 * i));
                    self.node(inner)?;
                    self.emit(Inst::Save(2 * i + 1));
                }
                None => self.node(inner)?,
            },
            Node::Concat(v) => {
                for x in v {
                    self.node(x)?;
                }
            }
            Node::Alt(v) => {
                let mut jumps = Vec::new();
                for (k, x) in v.iter().enumerate() {
                    if k + 1 < v.len() {
                        let split = self.emit(Inst::Split(0, 0));
                        self.node(x)?;
                        jumps.push(self.emit(Inst::Jmp(0)));
                        let next = self.prog.len();
                        self.prog[split] = Inst::Split(split + 1, next);
                    } else {
                        self.node(x)?;
                    }
                }
                let end = self.prog.len();
                for j in jumps {
                    self.prog[j] = Inst::Jmp(end);
                }
            }
            Node::Repeat(inner, min, max, greedy) => {
                for _ in 0..*min {
                    self.node(inner)?;
                }
                match max {
                    None => {
                        let split = self.emit(Inst::Split(0, 0));
                        self.node(inner)?;
                        self.emit(Inst::Jmp(split));
                        let out = self.prog.len();
                        self.prog[split] = if *greedy { Inst::Split(split + 1, out) } else { Inst::Split(out, split + 1) };
                    }
                    Some(m) => {
                        let mut splits = Vec::new();
                        for _ in *min..*m {
                            splits.push(self.emit(Inst::Split(0, 0)));
                            self.node(inner)?;
                        }
                        let out = self.prog.len();
                        for s in splits {
                            self.prog[s] = if *greedy { Inst::Split(s + 1, out) } else { Inst::Split(out, s + 1) };
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ Regex

#[derive(Clone)]
pub struct Regex {
    pattern: String,
    prog: Vec<Inst>,
    classes: Vec<ClassSet>,
    /// group count including group 0
    ngroups: usize,
    /// name of each group (index 0 = whole match)
    names: Vec<Option<String>>,
}

/// A decoded haystack: chars with their byte offsets.
struct Text {
    cs: Vec<(usize, char)>,
    len: usize,
}

impl Text {
    fn new(h: &str) -> Text {
        Text { cs: h.char_indices().collect(), len: h.len() }
    }
    fn byte(&self, i: usize) -> usize {
        if i < self.cs.len() {
            self.cs[i].0
        } else {
            self.len
        }
    }
    /// char index of a byte offset (a char boundary)
    fn index_of(&self, b: usize) -> usize {
        let (mut lo, mut hi) = (0, self.cs.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.cs[mid].0 < b {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

struct Thread {
    pc: usize,
    slots: Vec<Option<usize>>,
}

impl Regex {
    pub fn new(re: &str) -> Result<Regex, Error> {
        let mut p = Parser { pat: re.to_string(), cs: re.chars().collect(), i: 0, groups: 0, names: Vec::new() };
        let mut flags = Flags { i: false, m: false, s: false };
        let node = p.parse_alt(&mut flags, 0)?;
        let mut names: Vec<Option<String>> = vec![None; p.groups + 1];
        for (k, (name, _, _)) in p.names.iter().enumerate() {
            let _ = k;
            names[group_index_of(&p, name)] = Some(name.clone());
        }
        let mut c = Compiler { prog: Vec::new(), classes: Vec::new() };
        c.emit(Inst::Save(0));
        c.node(&node)?;
        c.emit(Inst::Save(1));
        c.emit(Inst::Match);
        Ok(Regex { pattern: re.to_string(), prog: c.prog, classes: c.classes, ngroups: p.groups + 1, names })
    }

    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    pub fn captures_len(&self) -> usize {
        self.ngroups
    }

    pub fn capture_names(&self) -> impl Iterator<Item = Option<&str>> {
        let v: Vec<Option<&str>> = self.names.iter().map(|n| n.as_deref()).collect();
        v.into_iter()
    }

    fn class_has(&self, k: usize, c: char) -> bool {
        let set = &self.classes[k];
        let mut inside = false;
        for &(a, b) in set.ranges.iter() {
            if a <= c && c <= b {
                inside = true;
                break;
            }
        }
        if !inside {
            for &(p, n) in set.perls.iter() {
                if perl_has(p, c) != n {
                    inside = true;
                    break;
                }
            }
        }
        inside != set.neg
    }

    fn assert_holds(&self, a: u8, t: &Text, i: usize) -> bool {
        let n = t.cs.len();
        match a {
            0 => i == 0,
            1 => i == n,
            2 => i == 0 || t.cs[i - 1].1 == '\n',
            3 => i == n || t.cs[i].1 == '\n',
            _ => {
                let before = i > 0 && word_char(t.cs[i - 1].1);
                let after = i < n && word_char(t.cs[i].1);
                (before != after) == (a == 4)
            }
        }
    }

    /// Follow the empty transitions from `pc` at char index `i`, adding threads in priority order.
    fn add(&self, list: &mut Vec<Thread>, seen: &mut [usize], stamp: usize, pc: usize, slots: Vec<Option<usize>>, t: &Text, i: usize) {
        let mut stack: Vec<(usize, Vec<Option<usize>>)> = vec![(pc, slots)];
        while let Some((pc, slots)) = stack.pop() {
            if seen[pc] == stamp {
                continue;
            }
            seen[pc] = stamp;
            match &self.prog[pc] {
                Inst::Jmp(x) => stack.push((*x, slots)),
                Inst::Split(x, y) => {
                    stack.push((*y, slots.clone()));
                    stack.push((*x, slots));
                }
                Inst::Save(k) => {
                    let mut s = slots;
                    if *k < s.len() {
                        s[*k] = Some(t.byte(i));
                    }
                    stack.push((pc + 1, s));
                }
                Inst::Assert(a) => {
                    if self.assert_holds(*a, t, i) {
                        stack.push((pc + 1, slots));
                    }
                }
                _ => list.push(Thread { pc, slots }),
            }
        }
    }

    /// Leftmost-first match starting at char index `start` or later: the slots.
    fn search(&self, t: &Text, start: usize) -> Option<Vec<Option<usize>>> {
        let n = t.cs.len();
        let nslots = self.ngroups * 2;
        let mut seen = vec![0usize; self.prog.len()];
        let mut clist: Vec<Thread> = Vec::new();
        let mut matched: Option<Vec<Option<usize>>> = None;
        let mut i = start;
        loop {
            if matched.is_none() {
                self.add(&mut clist, &mut seen, i + 1, 0, vec![None; nslots], t, i);
            }
            if clist.is_empty() {
                if matched.is_some() || i >= n {
                    break;
                }
                i += 1;
                continue;
            }
            let mut nlist: Vec<Thread> = Vec::new();
            let c = if i < n { Some(t.cs[i].1) } else { None };
            for th in clist {
                let ok = match (&self.prog[th.pc], c) {
                    (Inst::Match, _) => {
                        matched = Some(th.slots);
                        break;
                    }
                    (Inst::Char(x), Some(c)) => *x == c,
                    (Inst::Class(k), Some(c)) => self.class_has(*k, c),
                    (Inst::Any(nl), Some(c)) => *nl || c != '\n',
                    _ => false,
                };
                if ok {
                    self.add(&mut nlist, &mut seen, i + 2, th.pc + 1, th.slots, t, i + 1);
                }
            }
            if i >= n {
                break;
            }
            clist = nlist;
            i += 1;
        }
        matched
    }

    /// All matches (slots) from byte offset 0, skipping an empty match at the
    /// end of the previous match.
    fn all(&self, t: &Text, limit: usize) -> Vec<Vec<Option<usize>>> {
        let mut out = Vec::new();
        let mut pos = 0;
        let mut last_end: Option<usize> = None;
        while pos <= t.cs.len() && out.len() < limit {
            let m = match self.search(t, pos) {
                Some(m) => m,
                None => break,
            };
            let (s, e) = (m[0].unwrap_or(0), m[1].unwrap_or(0));
            if s == e && last_end == Some(e) {
                pos = t.index_of(e) + 1;
                continue;
            }
            last_end = Some(e);
            pos = t.index_of(e);
            out.push(m);
        }
        out
    }

    pub fn is_match(&self, haystack: &str) -> bool {
        self.search(&Text::new(haystack), 0).is_some()
    }

    pub fn find<'h>(&self, haystack: &'h str) -> Option<Match<'h>> {
        let m = self.search(&Text::new(haystack), 0)?;
        Some(Match { haystack, start: m[0].unwrap_or(0), end: m[1].unwrap_or(0) })
    }

    pub fn find_iter<'h>(&self, haystack: &'h str) -> impl Iterator<Item = Match<'h>> {
        let t = Text::new(haystack);
        let mut v: Vec<Match<'h>> = Vec::new();
        for m in self.all(&t, usize::MAX) {
            v.push(Match { haystack, start: m[0].unwrap_or(0), end: m[1].unwrap_or(0) });
        }
        v.into_iter()
    }

    pub fn captures<'h>(&self, haystack: &'h str) -> Option<Captures<'h>> {
        let m = self.search(&Text::new(haystack), 0)?;
        Some(Captures { haystack, slots: m, names: self.names.clone() })
    }

    pub fn captures_iter<'h>(&self, haystack: &'h str) -> impl Iterator<Item = Captures<'h>> {
        let t = Text::new(haystack);
        let mut v: Vec<Captures<'h>> = Vec::new();
        for m in self.all(&t, usize::MAX) {
            v.push(Captures { haystack, slots: m, names: self.names.clone() });
        }
        v.into_iter()
    }

    pub fn split<'h>(&self, haystack: &'h str) -> impl Iterator<Item = &'h str> {
        let t = Text::new(haystack);
        let mut out: Vec<&'h str> = Vec::new();
        let mut last = 0;
        for m in self.all(&t, usize::MAX) {
            let (s, e) = (m[0].unwrap_or(0), m[1].unwrap_or(0));
            out.push(&haystack[last..s]);
            last = e;
        }
        out.push(&haystack[last..]);
        out.into_iter()
    }

    pub fn splitn<'h>(&self, haystack: &'h str, limit: usize) -> impl Iterator<Item = &'h str> {
        let mut out: Vec<&'h str> = Vec::new();
        if limit == 0 {
            return out.into_iter();
        }
        let t = Text::new(haystack);
        let mut last = 0;
        for m in self.all(&t, limit - 1) {
            let (s, e) = (m[0].unwrap_or(0), m[1].unwrap_or(0));
            out.push(&haystack[last..s]);
            last = e;
        }
        out.push(&haystack[last..]);
        out.into_iter()
    }

    fn replace_n<R: Replacer>(&self, haystack: &str, limit: usize, rep: R) -> String {
        let mut rep = rep;
        let t = Text::new(haystack);
        let mut out = String::new();
        let mut last = 0;
        for m in self.all(&t, if limit == 0 { usize::MAX } else { limit }) {
            let (s, e) = (m[0].unwrap_or(0), m[1].unwrap_or(0));
            out.push_str(&haystack[last..s]);
            let caps = Captures { haystack, slots: m, names: self.names.clone() };
            rep.replace_append(&caps, &mut out);
            last = e;
        }
        out.push_str(&haystack[last..]);
        out
    }

    /// The first match replaced (`$1`, `$name`, `${name}`, `$$` in a string).
    pub fn replace<R: Replacer>(&self, haystack: &str, rep: R) -> String {
        self.replace_n(haystack, 1, rep)
    }

    pub fn replace_all<R: Replacer>(&self, haystack: &str, rep: R) -> String {
        self.replace_n(haystack, 0, rep)
    }

    pub fn replacen<R: Replacer>(&self, haystack: &str, limit: usize, rep: R) -> String {
        self.replace_n(haystack, limit, rep)
    }
}

fn group_index_of(p: &Parser, name: &str) -> usize {
    // groups are numbered by their opening parenthesis: count `(` before the name
    let pos = p.names.iter().find(|n| n.0 == name).map(|n| n.1).unwrap_or(0);
    let mut idx = 0;
    let mut k = 0;
    let mut in_class = false;
    while k < pos {
        let c = p.cs[k];
        if c == '\\' {
            k += 2;
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
        } else if c == '[' {
            in_class = true;
        } else if c == '(' {
            let next = p.cs.get(k + 1).copied();
            let named = next == Some('?') && (p.cs.get(k + 2) == Some(&'P') || p.cs.get(k + 2) == Some(&'<'));
            if next != Some('?') || named {
                idx += 1;
            }
        }
        k += 1;
    }
    idx
}

impl fmt::Display for Regex {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.pattern)
    }
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Regex({:?})", self.pattern)
    }
}

/// Escape the regex metacharacters of `text`.
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ------------------------------------------------------------------ Match, Captures

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Match<'h> {
    haystack: &'h str,
    start: usize,
    end: usize,
}

impl<'h> Match<'h> {
    pub fn start(&self) -> usize {
        self.start
    }
    pub fn end(&self) -> usize {
        self.end
    }
    pub fn len(&self) -> usize {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start..self.end
    }
    pub fn as_str(&self) -> &'h str {
        &self.haystack[self.start..self.end]
    }
}

impl<'h> fmt::Debug for Match<'h> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Match {{ start: {}, end: {}, string: {:?} }}", self.start, self.end, self.as_str())
    }
}

pub struct Captures<'h> {
    haystack: &'h str,
    slots: Vec<Option<usize>>,
    names: Vec<Option<String>>,
}

impl<'h> Captures<'h> {
    pub fn get(&self, i: usize) -> Option<Match<'h>> {
        match (self.slots.get(2 * i), self.slots.get(2 * i + 1)) {
            (Some(Some(s)), Some(Some(e))) => Some(Match { haystack: self.haystack, start: *s, end: *e }),
            _ => None,
        }
    }
    pub fn name(&self, name: &str) -> Option<Match<'h>> {
        let i = self.names.iter().position(|n| n.as_deref() == Some(name))?;
        self.get(i)
    }
    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        false
    }
    /// Expand `$1`, `$name`, `${name}`, `$$` into `dst`.
    pub fn expand(&self, replacement: &str, dst: &mut String) {
        let cs: Vec<char> = replacement.chars().collect();
        let mut k = 0;
        while k < cs.len() {
            let c = cs[k];
            if c != '$' {
                dst.push(c);
                k += 1;
                continue;
            }
            if k + 1 < cs.len() && cs[k + 1] == '$' {
                dst.push('$');
                k += 2;
                continue;
            }
            let (name, next) = if k + 1 < cs.len() && cs[k + 1] == '{' {
                let mut e = k + 2;
                while e < cs.len() && cs[e] != '}' {
                    e += 1;
                }
                if e >= cs.len() {
                    dst.push('$');
                    k += 1;
                    continue;
                }
                (cs[k + 2..e].iter().collect::<String>(), e + 1)
            } else {
                let mut e = k + 1;
                while e < cs.len() && (cs[e].is_ascii_alphanumeric() || cs[e] == '_') {
                    e += 1;
                }
                if e == k + 1 {
                    dst.push('$');
                    k += 1;
                    continue;
                }
                (cs[k + 1..e].iter().collect::<String>(), e)
            };
            let m = match name.parse::<usize>() {
                Ok(i) => self.get(i),
                Err(_) => self.name(&name),
            };
            if let Some(m) = m {
                dst.push_str(m.as_str());
            }
            k = next;
        }
    }
}

impl<'h> Index<usize> for Captures<'h> {
    type Output = str;
    fn index(&self, i: usize) -> &str {
        match self.get(i) {
            Some(m) => &self.haystack[m.start..m.end],
            None => panic!("no group at index '{}'", i),
        }
    }
}

impl<'h> Index<&str> for Captures<'h> {
    type Output = str;
    fn index(&self, name: &str) -> &str {
        match self.name(name) {
            Some(m) => &self.haystack[m.start..m.end],
            None => panic!("no group named '{}'", name),
        }
    }
}

impl<'h> fmt::Debug for Captures<'h> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut parts = Vec::new();
        for i in 0..self.names.len() {
            let key = match &self.names[i] {
                Some(n) => format!("{}/{:?}", i, n),
                None => format!("{}", i),
            };
            let val = match self.get(i) {
                Some(m) => format!("{}..{}/{:?}", m.start, m.end, m.as_str()),
                None => "None".to_string(),
            };
            parts.push(format!("{}: {}", key, val));
        }
        write!(f, "Captures({{{}}})", parts.join(", "))
    }
}

/// What `replace` accepts: a string with `$` references, or a closure.
pub trait Replacer {
    fn replace_append(&mut self, caps: &Captures, dst: &mut String);
}

impl Replacer for &str {
    fn replace_append(&mut self, caps: &Captures, dst: &mut String) {
        caps.expand(self, dst);
    }
}

impl Replacer for String {
    fn replace_append(&mut self, caps: &Captures, dst: &mut String) {
        caps.expand(self.as_str(), dst);
    }
}

impl Replacer for &String {
    fn replace_append(&mut self, caps: &Captures, dst: &mut String) {
        caps.expand(self.as_str(), dst);
    }
}

impl<F: FnMut(&Captures) -> String> Replacer for F {
    fn replace_append(&mut self, caps: &Captures, dst: &mut String) {
        dst.push_str(&self(caps));
    }
}
