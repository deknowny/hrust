//! Battery differential tests: every `tests/batteries/*.hrs` program is built
//! by cargo as a binary of a generated crate that depends on the *real* crates
//! the batteries mirror (`serde_json`, ...), and run with hrust, whose
//! batteries are written in the hrust subset. Stdout and the exit code must be
//! identical. The crate lives in `CARGO_TARGET_TMPDIR`; building it needs the
//! crates (network or a warm cargo cache). `HRUST_SKIP_ORACLE=1` skips the test.
//!
//! A program's leading `// hrust-args: --allow-...` lines grant permissions to
//! the hrust run (the native binary runs without a sandbox). A `// hrust-server`
//! line starts a local HTTP test server (`server`) and passes its base URL
//! (`http://127.0.0.1:PORT`) as the first program argument to both runs.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/http_server.rs"]
mod http_server;
use http_server::server;

/// The real crates the batteries mirror, as `Cargo.toml` dependency lines.
const DEPS: &str = r#"serde_json = "1"
regex = "1"
humantime = "2"
ureq = { version = "2", default-features = false }
"#;

struct Run {
    stdout: Vec<u8>,
    code: i32,
}

/// The program's extra arguments: the test server URL with `// hrust-server`.
fn program_args(text: &str) -> Vec<String> {
    if text.lines().skip_while(|l| l.starts_with("#!")).take_while(|l| l.starts_with("//")).any(|l| l.trim() == "// hrust-server") {
        vec![server()]
    } else {
        vec![]
    }
}

fn programs() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/batteries");
    let mut v: Vec<PathBuf> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().map(|e| e == "hrs").unwrap_or(false))
        .collect();
    v.sort();
    if let Ok(only) = std::env::var("HRUST_ONLY") {
        v.retain(|p| p.to_string_lossy().contains(&only));
    }
    v
}

fn stem(p: &Path) -> String {
    p.file_stem().unwrap().to_string_lossy().to_string()
}

/// Build all programs as binaries of one crate against the real crates.
fn build_oracle(progs: &[PathBuf]) -> Result<PathBuf, String> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("battery-oracle");
    let bin = dir.join("src/bin");
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let manifest = format!(
        "[package]\nname = \"battery-oracle\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\n{}\n[workspace]\n",
        DEPS
    );
    let mpath = dir.join("Cargo.toml");
    if std::fs::read_to_string(&mpath).ok().as_deref() != Some(manifest.as_str()) {
        std::fs::write(&mpath, &manifest).map_err(|e| e.to_string())?;
    }
    for old in std::fs::read_dir(&bin).map_err(|e| e.to_string())? {
        let p = old.map_err(|e| e.to_string())?.path();
        if !progs.iter().any(|q| stem(q) == stem(&p)) {
            let _ = std::fs::remove_file(p);
        }
    }
    for p in progs {
        let text = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        let dst = bin.join(format!("{}.rs", stem(p)));
        if std::fs::read_to_string(&dst).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&dst, text).map_err(|e| e.to_string())?;
        }
    }
    let out = Command::new(env!("CARGO"))
        .args(["build", "--release", "--quiet", "--bins"])
        .current_dir(&dir)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .map_err(|e| format!("cargo: {}", e))?;
    if !out.status.success() {
        return Err(format!("building the oracle crate failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(dir.join("target/release"))
}

fn run_native(exe: &Path, args: &[String]) -> Result<Run, String> {
    let r = Command::new(exe).args(args).output().map_err(|e| format!("{}: {}", exe.display(), e))?;
    Ok(Run { stdout: r.stdout, code: r.status.code().unwrap_or(-1) })
}

fn run_hrust(src: &Path) -> Result<Run, String> {
    let text = std::fs::read_to_string(src).map_err(|e| e.to_string())?;
    let file = src.to_string_lossy().to_string();
    let mut perms = hrust::perms::Permissions::default();
    for line in text.lines().skip_while(|l| l.starts_with("#!")).take_while(|l| l.starts_with("//")) {
        if let Some(flags) = line.strip_prefix("// hrust-args:") {
            for f in flags.split_whitespace() {
                perms.parse_flag(f).map_err(|e| e.to_string())?;
            }
        }
    }
    perms.args = vec![file.clone()];
    perms.args.extend(program_args(&text));
    let h = std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || {
            let prog = hrust::compile_source_with(&text, &file, &perms).map_err(|d| d.render(&file))?;
            let limits = hrust::vm::Limits { perms, ..Default::default() };
            let out = hrust::run_program(&prog, &limits, true);
            if out.code != 0 && !out.stderr.is_empty() {
                eprintln!("{}: hrust stderr:\n{}", file, out.stderr);
            }
            Ok(Run { stdout: out.stdout, code: out.code })
        })
        .map_err(|e| e.to_string())?;
    h.join().unwrap_or_else(|_| Err("hrust itself crashed (host panic)".to_string()))
}

#[test]
fn batteries_match_real_crates() {
    if std::env::var("HRUST_SKIP_ORACLE").is_ok() {
        eprintln!("HRUST_SKIP_ORACLE set: skipping battery differential tests");
        return;
    }
    let progs = programs();
    assert!(!progs.is_empty());
    let bins = build_oracle(&progs).unwrap_or_else(|e| panic!("{}", e));
    let mut failures = Vec::new();
    for p in &progs {
        let name = stem(p);
        let exe = bins.join(if cfg!(windows) { format!("{}.exe", name) } else { name.clone() });
        let args = program_args(&std::fs::read_to_string(p).unwrap_or_default());
        let r = match run_native(&exe, &args) {
            Ok(r) => r,
            Err(e) => {
                failures.push(format!("{}: {}", name, e));
                continue;
            }
        };
        let h = match run_hrust(p) {
            Ok(h) => h,
            Err(e) => {
                failures.push(format!("{}: hrust rejected the program:\n{}", name, e));
                continue;
            }
        };
        if h.stdout != r.stdout {
            let (a, b) = (String::from_utf8_lossy(&r.stdout).to_string(), String::from_utf8_lossy(&h.stdout).to_string());
            let first = a.lines().zip(b.lines()).position(|(x, y)| x != y).unwrap_or(a.lines().count().min(b.lines().count()));
            failures.push(format!(
                "{}: stdout differs at line {}\n  real:  {}\n  hrust: {}",
                name,
                first + 1,
                a.lines().nth(first).unwrap_or("<end>"),
                b.lines().nth(first).unwrap_or("<end>")
            ));
            continue;
        }
        if h.code != r.code {
            failures.push(format!("{}: exit code differs: real {} hrust {}", name, r.code, h.code));
        }
    }
    if !failures.is_empty() {
        panic!("{} of {} battery programs failed:\n\n{}", failures.len(), progs.len(), failures.join("\n\n"));
    }
    eprintln!("{} battery programs: hrust output identical to the real crates", progs.len());
}

/// Every battery source is itself valid Rust: rustc compiles it as a library
/// crate of the same name (the subset rule holds for the batteries too).
#[test]
fn batteries_are_rust() {
    if Command::new("rustc").arg("--version").output().is_err() {
        eprintln!("rustc not found: skipping");
        return;
    }
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("battery-libs");
    std::fs::create_dir_all(&out).unwrap();
    // the leaf primitives (`hrust_rt::*`) as a native crate
    let rt = Path::new(env!("CARGO_MANIFEST_DIR")).join("batteries/hrust_rt.rs");
    let c = Command::new("rustc")
        .args(["--edition", "2021", "--crate-type", "lib", "--crate-name", "hrust_rt", "-D", "warnings", "--out-dir"])
        .arg(&out)
        .arg(&rt)
        .output()
        .unwrap();
    assert!(c.status.success(), "batteries/hrust_rt.rs does not compile:\n{}", String::from_utf8_lossy(&c.stderr));
    // the std facade of the hrust-std crate over it
    let facade = Path::new(env!("CARGO_MANIFEST_DIR")).join("batteries/hrust_std.rs");
    let c = Command::new("rustc")
        .args(["--edition", "2021", "--crate-type", "lib", "--crate-name", "hrust_std", "-D", "warnings", "-L"])
        .arg(&out)
        .args(["--extern", "hrust_rt", "--out-dir"])
        .arg(&out)
        .arg(&facade)
        .output()
        .unwrap();
    assert!(c.status.success(), "batteries/hrust_std.rs does not compile:\n{}", String::from_utf8_lossy(&c.stderr));
    for (name, _, src) in hrust::batteries::BATTERIES {
        let rs = out.join(format!("{}.rs", name));
        std::fs::write(&rs, src).unwrap();
        let mut cmd = Command::new("rustc");
        cmd.args(["--edition", "2021", "--crate-type", "lib", "--crate-name", name, "-D", "warnings", "-L"])
            .arg(&out)
            .args(["--extern", "hrust_rt"]);
        if *name == "hrust_os" {
            // extension traits on the std overlay's types: built against hrust-std
            // under the name `std`, as cargo builds the `hrust-os` crate
            cmd.arg("--extern").arg(format!("std={}", out.join("libhrust_std.rlib").display()));
        }
        let c = cmd.arg("--out-dir").arg(&out).arg(&rs).output().unwrap();
        assert!(c.status.success(), "battery `{}` is not valid Rust:\n{}", name, String::from_utf8_lossy(&c.stderr));
    }
}
