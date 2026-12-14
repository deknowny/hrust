//! Differential tests: every `tests/programs/*.hrs` is compiled with
//! rustc with the semantics of `cargo run` (debug assertions and overflow
//! checks on; optimized only for speed of the test) and run with hrust;
//! stdout and the exit code must be
//! identical, and for panics the location and message must match.
//! A directory with `main.hrs` is a multi-file program: its `.hrs` files are
//! copied as `.rs` files with the same layout and `main.rs` is compiled.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

struct Run {
    stdout: Vec<u8>,
    code: i32,
    panic: Option<(String, String)>,
}

/// Extract (line:col, message) from a panic report on stderr.
fn panic_of(stderr: &str) -> Option<(String, String)> {
    let i = stderr.find("panicked at ")?;
    let rest = &stderr[i + "panicked at ".len()..];
    let colon_nl = rest.find(":\n")?;
    let loc = &rest[..colon_nl];
    let mut parts = loc.rsplitn(3, ':');
    let col = parts.next()?;
    let line = parts.next()?;
    let msg_all = &rest[colon_nl + 2..];
    let msg = match msg_all.find("\nnote: ") {
        Some(k) => &msg_all[..k],
        None => msg_all.trim_end(),
    };
    Some((format!("{}:{}", line, col), msg.to_string()))
}

/// Copy a directory of `.hrs` files to `.rs` files with the same layout.
fn copy_as_rs(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(from).map_err(|e| e.to_string())? {
        let p = e.map_err(|e| e.to_string())?.path();
        if p.is_dir() {
            copy_as_rs(&p, &to.join(p.file_name().unwrap()))?;
        } else if p.extension().map(|x| x == "hrs").unwrap_or(false) {
            let stem = p.file_stem().unwrap().to_string_lossy().to_string();
            std::fs::copy(&p, to.join(format!("{}.rs", stem))).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn label(src: &Path) -> String {
    if src.file_name().map(|n| n == "main.hrs").unwrap_or(false) {
        format!("{}/", src.parent().unwrap().file_name().unwrap().to_string_lossy())
    } else {
        src.file_name().unwrap().to_string_lossy().to_string()
    }
}

fn run_rustc(src: &Path, out_dir: &Path) -> Result<Run, String> {
    let name = src.file_stem().unwrap().to_string_lossy().to_string();
    let (rs, name) = if name == "main" {
        let dir_name = src.parent().unwrap().file_name().unwrap().to_string_lossy().to_string();
        let dir = out_dir.join(format!("{}.d", dir_name));
        copy_as_rs(src.parent().unwrap(), &dir)?;
        (dir.join("main.rs"), dir_name)
    } else {
        let rs = out_dir.join(format!("{}.rs", name));
        std::fs::copy(src, &rs).map_err(|e| e.to_string())?;
        (rs, name)
    };
    let exe = out_dir.join(&name);
    let c = Command::new("rustc")
        .args(["--edition", "2021", "-C", "opt-level=1", "-C", "debug-assertions=on", "-C", "overflow-checks=on", "-o"])
        .arg(&exe)
        .arg(&rs)
        .output()
        .map_err(|e| format!("rustc: {}", e))?;
    if !c.status.success() {
        return Err(format!("rustc rejected {}:\n{}", src.display(), String::from_utf8_lossy(&c.stderr)));
    }
    let r = Command::new(&exe).output().map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&r.stderr).to_string();
    Ok(Run { stdout: r.stdout, code: r.status.code().unwrap_or(-1), panic: panic_of(&stderr) })
}

fn run_hrust(src: &Path) -> Result<Run, String> {
    let text = std::fs::read_to_string(src).map_err(|e| e.to_string())?;
    let file = src.to_string_lossy().to_string();
    // `// hrust-args: --allow-read=...` lines grant permissions to the hrust run
    let mut perms = hrust::perms::Permissions::default();
    // a `#!/usr/bin/env -S hrust run --allow-...` line grants its flags too
    if let Some(shebang) = text.lines().next().filter(|l| l.starts_with("#!")) {
        for f in shebang.split_whitespace().filter(|w| w.starts_with("--allow")) {
            perms.parse_flag(f).map_err(|e| e.to_string())?;
        }
    }
    for line in text.lines().skip_while(|l| l.starts_with("#!")).take_while(|l| l.starts_with("//")) {
        if let Some(flags) = line.strip_prefix("// hrust-args:") {
            for f in flags.split_whitespace() {
                perms.parse_flag(f).map_err(|e| e.to_string())?;
            }
        }
    }
    let h = std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || {
            let prog = hrust::compile_source_with(&text, &file, &perms).map_err(|d| d.render(&file))?;
            let limits = hrust::vm::Limits { perms, ..Default::default() };
            let out = hrust::run_program(&prog, &limits, true);
            Ok(Run { stdout: out.stdout, code: out.code, panic: panic_of(&out.stderr) })
        })
        .map_err(|e| e.to_string())?;
    h.join().unwrap_or_else(|_| Err("hrust itself crashed (host panic)".to_string()))
}

fn programs() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut v: Vec<PathBuf> = ["tests/programs", "examples"]
        .iter()
        .flat_map(|d| std::fs::read_dir(root.join(d)).unwrap().map(|e| e.unwrap().path()))
        .map(|p| if p.is_dir() { p.join("main.hrs") } else { p })
        .filter(|p| p.is_file() && p.extension().map(|e| e == "hrs").unwrap_or(false))
        .collect();
    v.sort();
    if let Ok(only) = std::env::var("HRUST_ONLY") {
        v.retain(|p| p.to_string_lossy().contains(&only));
    }
    v
}

#[test]
fn differential() {
    if Command::new("rustc").arg("--version").output().is_err() {
        eprintln!("rustc not found: skipping differential tests");
        return;
    }
    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("diff");
    std::fs::create_dir_all(&out_dir).unwrap();
    let progs = programs();
    assert!(!progs.is_empty());
    let queue = Arc::new(Mutex::new(progs.clone()));
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let workers: usize = std::env::var("HRUST_JOBS").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
    let mut handles = vec![];
    for _ in 0..workers {
        let queue = queue.clone();
        let failures = failures.clone();
        let out_dir = out_dir.clone();
        handles.push(std::thread::spawn(move || loop {
            let p = match queue.lock().unwrap().pop() {
                Some(p) => p,
                None => break,
            };
            let name = label(&p);
            let fail = |m: String| failures.lock().unwrap().push(format!("{}: {}", name, m));
            let r = match run_rustc(&p, &out_dir) {
                Ok(r) => r,
                Err(e) => {
                    fail(e);
                    continue;
                }
            };
            let h = match run_hrust(&p) {
                Ok(h) => h,
                Err(e) => {
                    fail(format!("hrust rejected the program:\n{}", e));
                    continue;
                }
            };
            if h.stdout != r.stdout {
                fail(format!(
                    "stdout differs\n--- rustc\n{}\n--- hrust\n{}",
                    String::from_utf8_lossy(&r.stdout),
                    String::from_utf8_lossy(&h.stdout)
                ));
                continue;
            }
            if h.code != r.code {
                fail(format!("exit code differs: rustc {} hrust {} ({:?})", r.code, h.code, h.panic));
                continue;
            }
            if h.panic != r.panic {
                fail(format!("panic differs:\n  rustc {:?}\n  hrust {:?}", r.panic, h.panic));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let f = failures.lock().unwrap();
    if !f.is_empty() {
        panic!("{} of {} programs failed:\n\n{}", f.len(), progs.len(), f.join("\n\n"));
    }
    eprintln!("{} programs: hrust output identical to rustc", progs.len());
}
