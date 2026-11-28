//! `hrust check` errors: each `tests/check/*.hrs` starts with
//! `// ERROR <code> <line>:<col>[, <code> <line>:<col> ...]` and must be
//! rejected with exactly those errors, in that order.
//!
//! A second line `// rustc: <code> <line>:<col>[, ...]` (code `-` for an error
//! without one, as syntax errors) is rustc's verdict on the same file: it is
//! checked against `rustc --edition 2021 --emit=metadata` when rustc is
//! installed, and hrust must report the same errors at the same positions in
//! the same order, with rustc's messages (hrust may add details after them:
//! "mismatched types: expected `i32`, found `&str`").

use std::path::{Path, PathBuf};
use std::process::Command;

/// (code, "line:col", message) of every error rustc reports.
fn rustc_errors(src: &Path, out_dir: &Path) -> Vec<(String, String, String)> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let rs = out_dir.join(format!("{}.rs", name));
    std::fs::copy(src, &rs).unwrap();
    let out = Command::new("rustc")
        .args(["--edition", "2021", "--emit=metadata", "--crate-type", "bin", "-o"])
        .arg(out_dir.join(format!("{}.rmeta", name)))
        .arg(&rs)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut errs = Vec::new();
    let mut lines = stderr.lines();
    while let Some(l) = lines.next() {
        let (code, msg) = if let Some(rest) = l.strip_prefix("error[") {
            let (c, m) = rest.split_once("]: ").unwrap_or((rest, ""));
            (c.to_string(), m.to_string())
        } else if let Some(m) = l.strip_prefix("error: ") {
            if m.starts_with("aborting due to") || m.starts_with("could not compile") {
                continue;
            }
            ("-".to_string(), m.to_string())
        } else {
            continue;
        };
        for l2 in lines.by_ref() {
            if let Some(loc) = l2.trim_start().strip_prefix("--> ") {
                let mut parts = loc.rsplitn(3, ':');
                let col = parts.next().unwrap_or("0");
                let line = parts.next().unwrap_or("0");
                errs.push((code, format!("{}:{}", line, col), msg));
                break;
            }
        }
    }
    errs
}

#[test]
fn check_errors() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/check");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let have_rustc = Command::new("rustc").arg("--version").output().is_ok();
    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("check");
    std::fs::create_dir_all(&out_dir).unwrap();
    let mut failures = Vec::new();
    let mut compared = 0;
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let first = src.lines().next().unwrap();
        let want: Vec<String> = first.trim_start_matches("// ERROR ").split(',').map(|x| x.trim().to_string()).collect();
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let rustc_want: Option<Vec<(String, String)>> = src.lines().nth(1).and_then(|l| l.strip_prefix("// rustc: ")).map(|l| {
            l.split(',')
                .map(|x| {
                    let mut it = x.split_whitespace();
                    (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string())
                })
                .collect()
        });
        let rustc_got = match (&rustc_want, have_rustc) {
            (Some(w), true) => {
                let got = rustc_errors(f, &out_dir);
                let short: Vec<(String, String)> = got.iter().map(|x| (x.0.clone(), x.1.clone())).collect();
                if &short != w {
                    failures.push(format!("{}: header says rustc {:?}, rustc says {:?}", name, w, short));
                }
                compared += 1;
                Some(got)
            }
            _ => None,
        };
        match hrust::check_source(&src) {
            Ok(_) => failures.push(format!("{}: accepted, expected {}", name, want.join(", "))),
            Err(d) => {
                let got: Vec<String> = d.all().iter().map(|x| format!("{} {}:{}", x.code, x.pos.line, x.pos.col)).collect();
                if got != want {
                    let msgs: Vec<String> = d.all().iter().map(|x| x.msg.clone()).collect();
                    failures.push(format!("{}: expected [{}], got [{}]: {}", name, want.join(", "), got.join(", "), msgs.join(" | ")));
                }
                if let Some(w) = &rustc_want {
                    let pos: Vec<String> = d.all().iter().map(|x| format!("{}:{}", x.pos.line, x.pos.col)).collect();
                    let rpos: Vec<String> = w.iter().map(|x| x.1.clone()).collect();
                    if pos != rpos {
                        failures.push(format!("{}: rustc reports at {:?}, hrust at {:?}", name, rpos, pos));
                    }
                }
                if let Some(r) = &rustc_got {
                    for (x, (_, at, msg)) in d.all().iter().zip(r.iter()) {
                        if !x.msg.starts_with(msg.as_str()) {
                            failures.push(format!("{}: at {}: rustc says `{}`, hrust says `{}`", name, at, msg, x.msg));
                        }
                    }
                }
            }
        }
    }
    if have_rustc {
        eprintln!("check: {} files compared with rustc", compared);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 10);
}
