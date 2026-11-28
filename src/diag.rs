//! Diagnostics with `.hrs` positions.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash, PartialOrd, Ord)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
    /// source file: 0 = the main file, others are module files (`mod foo;`)
    pub file: u32,
    /// for code written in a `macro_rules!` body: (line, col, file) of the
    /// outermost invocation, where rustc reports its panics (errors found by
    /// `check` are reported in the body, at `line:col`)
    pub site: Option<(u32, u32, u32)>,
}

impl Pos {
    /// Where a panic at this position is reported: the invocation for
    /// expanded code.
    pub fn runtime(self) -> Pos {
        match self.site {
            Some((line, col, file)) => Pos { line, col, file, site: None },
            None => self,
        }
    }
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub msg: String,
    pub pos: Pos,
    /// file name when the error is in a module file (else the caller's file)
    pub file: Option<String>,
    /// further errors reported together with this one (in order)
    pub more: Vec<Diag>,
}

impl Diag {
    pub fn new(code: &'static str, msg: impl Into<String>, pos: Pos) -> Diag {
        let mut msg = msg.into();
        if msg.contains(crate::macros::HYGIENE_MARK) {
            msg = crate::macros::strip_marks(&msg);
        }
        Diag { code, msg, pos, file: None, more: vec![] }
    }

    /// One diagnostic carrying several errors (the first is the primary one).
    pub fn many(mut errs: Vec<Diag>) -> Option<Diag> {
        if errs.is_empty() {
            return None;
        }
        let mut first = errs.remove(0);
        first.more.extend(errs);
        Some(first)
    }

    /// All errors, in order.
    pub fn all(&self) -> Vec<&Diag> {
        let mut v = vec![self];
        v.extend(self.more.iter());
        v
    }

    fn render_one(&self, file: &str) -> String {
        let file = self.file.as_deref().unwrap_or(file);
        format!("error[{}]: {}\n --> {}:{}:{}\n", self.code, self.msg, file, self.pos.line, self.pos.col)
    }

    /// Every error, then `error: aborting due to N previous error(s)` as rustc does.
    pub fn render(&self, file: &str) -> String {
        let mut out = String::new();
        for d in self.all() {
            out.push_str(&d.render_one(file));
            out.push('\n');
        }
        let n = 1 + self.more.len();
        out.push_str(&format!("error: aborting due to {} previous error{}\n", n, if n == 1 { "" } else { "s" }));
        out
    }
}
