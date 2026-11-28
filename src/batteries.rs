//! Batteries: library crates written in the hrust subset itself and shipped
//! inside the binary. A program that names one (`serde_json::from_str`,
//! `use regex::Regex`) gets its source parsed as an extern crate (a root
//! module reachable from every module by its name, like Rust's extern
//! prelude). Each battery mirrors a subset of the real crate's API, so the same
//! program compiled by rustc against the real crate prints the same; the
//! differential tests in `tests/batteries.rs` check exactly that.

use crate::lexer::{Tok, Token};

/// (crate name, file name shown in errors, source)
pub const BATTERIES: &[(&str, &str, &str)] = &[
    ("serde_json", "<batteries>/serde_json.hrs", include_str!("../batteries/serde_json.hrs")),
    ("regex", "<batteries>/regex.hrs", include_str!("../batteries/regex.hrs")),
    ("humantime", "<batteries>/humantime.hrs", include_str!("../batteries/humantime.hrs")),
];

/// Battery crates named in a token stream (`name ::`).
pub fn mentioned(toks: &[Token], out: &mut Vec<&'static str>) {
    for w in toks.windows(2) {
        if let (Tok::Ident(n), Tok::Punct("::")) = (&w[0].tok, &w[1].tok) {
            if let Some((name, _, _)) = BATTERIES.iter().find(|b| b.0 == n) {
                if !out.contains(name) {
                    out.push(name);
                }
            }
        }
    }
}

pub fn source(name: &str) -> Option<(&'static str, &'static str)> {
    BATTERIES.iter().find(|b| b.0 == name).map(|b| (b.1, b.2))
}
