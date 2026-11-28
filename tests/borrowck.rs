//! Borrow-checker corpus: each `tests/borrowck/*.hrs` starts with
//! `// rustc: ok` or `// rustc: E0xxx LINE` (rustc's verdict and the line of
//! its first error). The test checks that header against
//! `rustc --edition 2021 --emit=metadata` (the corpus stays true to rustc) and
//! compares `hrust check`: programs rustc accepts must be accepted, and a
//! rejection must be on rustc's line. Rejections hrust does not produce yet are
//! listed as pending; `HRUST_BORROWCK_STRICT=1` turns them into failures.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, PartialEq)]
enum Verdict {
    Ok,
    Err(String, u32),
}

fn header(src: &str) -> Option<Verdict> {
    let first = src.lines().next()?;
    let rest = first.strip_prefix("// rustc: ")?;
    if rest.trim() == "ok" {
        return Some(Verdict::Ok);
    }
    let mut it = rest.split_whitespace();
    let code = it.next()?.to_string();
    let line = it.next()?.parse().ok()?;
    Some(Verdict::Err(code, line))
}

/// rustc's verdict: the first `error[Exxxx]` and the line its `-->` points at.
fn rustc_verdict(src: &Path, out_dir: &Path) -> Result<Verdict, String> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let rs = out_dir.join(format!("{}.rs", name));
    std::fs::copy(src, &rs).map_err(|e| e.to_string())?;
    let meta = out_dir.join(format!("{}.rmeta", name));
    let out = Command::new("rustc")
        .args(["--edition", "2021", "--emit=metadata", "--crate-type", "bin", "-o"])
        .arg(&meta)
        .arg(&rs)
        .output()
        .map_err(|e| format!("rustc: {}", e))?;
    if out.status.success() {
        return Ok(Verdict::Ok);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut lines = stderr.lines();
    while let Some(l) = lines.next() {
        if let Some(rest) = l.strip_prefix("error[") {
            let code = rest.split(']').next().unwrap_or("").to_string();
            for l2 in lines.by_ref() {
                if let Some(loc) = l2.trim_start().strip_prefix("--> ") {
                    let mut parts = loc.rsplitn(3, ':');
                    let _col = parts.next();
                    let line = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    return Ok(Verdict::Err(code, line));
                }
            }
        }
    }
    Err(format!("rustc failed without an error code:\n{}", stderr))
}

fn files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/borrowck");
    let mut v: Vec<PathBuf> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().map(|e| e == "hrs").unwrap_or(false)).collect();
    v.sort();
    v
}

#[test]
fn borrowck_corpus() {
    let files = files();
    assert!(files.len() >= 40, "borrowck corpus too small");
    let have_rustc = Command::new("rustc").arg("--version").output().is_ok();
    let strict = std::env::var("HRUST_BORROWCK_STRICT").is_ok();
    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("borrowck");
    std::fs::create_dir_all(&out_dir).unwrap();
    let mut failures = Vec::new();
    let mut pending = Vec::new();
    let mut agree = 0;
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(f).unwrap();
        let expected = match header(&src) {
            Some(h) => h,
            None => {
                failures.push(format!("{}: missing `// rustc: ok` / `// rustc: E0xxx LINE` header", name));
                continue;
            }
        };
        if have_rustc {
            match rustc_verdict(f, &out_dir) {
                Ok(v) if v == expected => {}
                Ok(v) => failures.push(format!("{}: header says {:?}, rustc says {:?}", name, expected, v)),
                Err(e) => failures.push(format!("{}: {}", name, e)),
            }
        }
        let got = hrust::check_source(&src);
        match (&expected, got) {
            (Verdict::Ok, Ok(_)) => agree += 1,
            (Verdict::Ok, Err(d)) => failures.push(format!("{}: rustc accepts, hrust rejects at {}: [{}] {}", name, d.pos, d.code, d.msg)),
            (Verdict::Err(code, line), Ok(_)) => pending.push(format!("{}: rustc {} at line {}, hrust accepts", name, code, line)),
            (Verdict::Err(code, line), Err(d)) => {
                if d.pos.line == *line {
                    agree += 1;
                } else {
                    failures.push(format!("{}: rustc {} at line {}, hrust [{}] at {}: {}", name, code, line, d.code, d.pos, d.msg));
                }
            }
        }
    }
    eprintln!("borrowck corpus: {} of {} agree with rustc, {} pending", agree, files.len(), pending.len());
    for p in &pending {
        eprintln!("  pending: {}", p);
    }
    if strict {
        failures.extend(pending);
    }
    assert!(failures.is_empty(), "{} borrowck corpus failures:\n{}", failures.len(), failures.join("\n"));
}
