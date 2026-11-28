//! Diagnostics with `.hrs` positions.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash, PartialOrd, Ord)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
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
}

impl Diag {
    pub fn new(code: &'static str, msg: impl Into<String>, pos: Pos) -> Diag {
        Diag { code, msg: msg.into(), pos }
    }

    pub fn render(&self, file: &str) -> String {
        format!("error[{}]: {}\n --> {}:{}:{}\n", self.code, self.msg, file, self.pos.line, self.pos.col)
    }
}
