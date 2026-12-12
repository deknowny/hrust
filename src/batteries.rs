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
    ("std_process", "<batteries>/std_process.hrs", include_str!("../batteries/std_process.hrs")),
    ("std_fs", "<batteries>/std_fs.hrs", include_str!("../batteries/std_fs.hrs")),
    ("std_net", "<batteries>/std_net.hrs", include_str!("../batteries/std_net.hrs")),
    ("ureq", "<batteries>/ureq.hrs", include_str!("../batteries/ureq.hrs")),
];

/// Batteries whose mention needs a capability (`ureq::get` needs `--allow-net`).
pub const BATTERY_CAPS: &[(&str, &str)] = &[("ureq", "net"), ("std_fs", "fs")];

/// Parts of std implemented as batteries: `std::<module>::Item` paths (all
/// items but `except`) are rewritten to the battery, which needs `--allow-<cap>`.
/// (std module, battery, capability, items that stay native)
pub const STD_OVERLAYS: &[(&str, &str, &str, &[&str])] = &[
    ("process", "std_process", "run", &["exit"]),
    ("net", "std_net", "net", &[]),
    (
        "fs",
        "std_fs",
        "fs",
        &[
            "read",
            "read_to_string",
            "write",
            "create_dir",
            "create_dir_all",
            "remove_file",
            "remove_dir",
            "remove_dir_all",
            "rename",
            "copy",
            "exists",
        ],
    ),
];

/// The battery a std path is served by: `std::process::Command` -> `std_process::Command`.
pub fn std_overlay(path: &[String]) -> Option<Vec<String>> {
    if path.len() < 3 || !matches!(path[0].as_str(), "std" | "core" | "alloc") {
        return None;
    }
    let (_, battery, _, except) = STD_OVERLAYS.iter().find(|o| o.0 == path[1])?;
    if except.contains(&path[2].as_str()) {
        return None;
    }
    let mut out = vec![battery.to_string()];
    out.extend(path[2..].iter().cloned());
    Some(out)
}

/// Std overlays a token stream uses (`std :: process :: X`, X not native),
/// with the capability they need and the position of the first mention.
pub fn std_mentions(toks: &[Token], out: &mut Vec<(&'static str, &'static str, crate::diag::Pos)>) {
    if !out.iter().any(|entry| entry.0 == "std_fs") {
        if let Some(window) = toks.windows(4).find(|w| {
            matches!((&w[0].tok, &w[1].tok, &w[2].tok),
                (Tok::Ident(s), Tok::Punct("::"), Tok::Ident(m)) if s == "std" && m == "fs")
                && !matches!(w[3].tok, Tok::Punct("::"))
        }) {
            // A module import can later refer to FileLock or write_atomic
            // through the local alias, e.g. `use std::fs; fs::FileLock`.
            out.push(("std_fs", "fs", window[0].pos));
        }
    }
    for w in toks.windows(5) {
        if let (Tok::Ident(s), Tok::Punct("::"), Tok::Ident(m), Tok::Punct("::")) = (&w[0].tok, &w[1].tok, &w[2].tok, &w[3].tok) {
            if s != "std" {
                continue;
            }
            if let Some((_, battery, cap, except)) = STD_OVERLAYS.iter().find(|o| o.0 == m) {
                let native = matches!(&w[4].tok, Tok::Ident(x) if except.contains(&x.as_str()));
                if !native && !out.iter().any(|x| x.0 == *battery) {
                    out.push((battery, cap, w[0].pos));
                }
            }
        }
    }
}

/// Battery crates named in a token stream (`name ::`), with the first mention.
pub fn mentioned(toks: &[Token], out: &mut Vec<&'static str>, at: &mut Vec<(&'static str, crate::diag::Pos)>) {
    for w in toks.windows(2) {
        if let (Tok::Ident(n), Tok::Punct("::")) = (&w[0].tok, &w[1].tok) {
            if let Some((name, _, _)) = BATTERIES.iter().find(|b| b.0 == n) {
                if !out.contains(name) {
                    out.push(name);
                    at.push((name, w[0].pos));
                }
            }
        }
    }
}

pub fn source(name: &str) -> Option<(&'static str, &'static str)> {
    BATTERIES.iter().find(|b| b.0 == name).map(|b| (b.1, b.2))
}
