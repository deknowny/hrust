//! `hrust check` errors: each `tests/check/*.hrs` starts with
//! `// ERROR <code> <line>:<col>` and must be rejected with exactly that.

#[test]
fn check_errors() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/check");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let mut failures = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let first = src.lines().next().unwrap();
        let mut it = first.trim_start_matches("// ERROR ").split(' ');
        let code = it.next().unwrap().to_string();
        let at = it.next().unwrap().to_string();
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        match hrust::check_source(&src) {
            Ok(_) => failures.push(format!("{}: accepted, expected {} at {}", name, code, at)),
            Err(d) => {
                let got = format!("{}:{}", d.pos.line, d.pos.col);
                if d.code != code || got != at {
                    failures.push(format!("{}: expected {} at {}, got {} at {}: {}", name, code, at, d.code, got, d.msg));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 10);
}
