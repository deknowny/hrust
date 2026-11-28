//! `hrust check` errors: each `tests/check/*.hrs` starts with
//! `// ERROR <code> <line>:<col>[, <code> <line>:<col> ...]` and must be
//! rejected with exactly those errors, in that order.

#[test]
fn check_errors() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/check");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let mut failures = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let first = src.lines().next().unwrap();
        let want: Vec<String> = first.trim_start_matches("// ERROR ").split(',').map(|x| x.trim().to_string()).collect();
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        match hrust::check_source(&src) {
            Ok(_) => failures.push(format!("{}: accepted, expected {}", name, want.join(", "))),
            Err(d) => {
                let got: Vec<String> = d.all().iter().map(|x| format!("{} {}:{}", x.code, x.pos.line, x.pos.col)).collect();
                if got != want {
                    let msgs: Vec<String> = d.all().iter().map(|x| x.msg.clone()).collect();
                    failures.push(format!("{}: expected [{}], got [{}]: {}", name, want.join(", "), got.join(", "), msgs.join(" | ")));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(files.len() >= 10);
}
