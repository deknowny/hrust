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
    /// the source line at `pos`, when the source is known
    pub line_text: Option<String>,
    /// a suggestion, shown as rustc's `= help:` line
    pub help: Option<String>,
}

impl Diag {
    pub fn new(code: &'static str, msg: impl Into<String>, pos: Pos) -> Diag {
        let mut msg = msg.into();
        if msg.contains(crate::macros::HYGIENE_MARK) {
            msg = crate::macros::strip_marks(&msg);
        }
        Diag { code, msg, pos, file: None, more: vec![], line_text: None, help: None }
    }

    /// The same diagnostic with a suggestion.
    pub fn with_help(mut self, help: impl Into<String>) -> Diag {
        self.help = Some(help.into());
        self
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
        let line = self.pos.line.to_string();
        let pad = " ".repeat(line.len());
        let mut out = format!("error[{}]: {}\n{}--> {}:{}:{}\n", self.code, self.msg, pad, file, self.pos.line, self.pos.col);
        if let Some(text) = &self.line_text {
            let text = text.trim_end();
            // the caret under the token at the column (tabs kept, so it lines up)
            let col = (self.pos.col as usize).saturating_sub(1);
            let lead: String = text.chars().take(col).map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
            let rest: Vec<char> = text.chars().skip(col).collect();
            let word = |c: &char| c.is_alphanumeric() || *c == '_';
            // a name, with the rest of its path (`std::fs::read`)
            let mut len = match rest.first() {
                Some(c) if word(c) => rest.iter().take_while(|c| word(c)).count(),
                _ => 1,
            };
            while rest.first().is_some_and(word)
                && rest.get(len) == Some(&':')
                && rest.get(len + 1) == Some(&':')
                && rest.get(len + 2).is_some_and(word)
            {
                len += 2 + rest[len + 2..].iter().take_while(|c| word(c)).count();
            }
            out.push_str(&format!("{} |\n{} | {}\n{} | {}{}\n", pad, line, text, pad, lead, "^".repeat(len)));
        }
        if let Some(help) = &self.help {
            if self.line_text.is_some() {
                out.push_str(&format!("{} |\n", pad));
            }
            out.push_str(&format!("{} = help: {}\n", pad, help));
        }
        out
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
