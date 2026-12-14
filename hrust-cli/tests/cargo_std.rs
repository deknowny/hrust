//! `hrust run` == the program compiled by cargo with hrust-std. Every program
//! of `tests/programs`, `examples`, `tests/batteries` and `tests/modes` (the
//! permission matrix: paths, hosts and programs outside the grant, H013, the
//! virtual clock, `env::args`) runs in the VM, and is compiled by rustc as an
//! ordinary Cargo crate: the program's files unchanged (`.hrs` -> `.rs`), its
//! dependency `std` is the `hrust-std` package of this repository and each
//! battery it uses is the matching `hrust-std/<battery>` package (see the
//! README, "Speed: cargo with hrust-std"). Stdout, the exit code and stderr
//! must be identical. Stderr is compared after removing what only Rust's
//! runtime prints (thread ids in panic reports, the `RUST_BACKTRACE` note) and
//! blank lines.
//!
//! As a user would, the harness runs `hrust check` with the program's flags
//! first: a program it rejects (H013, ...) is not given to cargo, and the
//! check's output must equal `hrust run`'s. The flags reach the binary as
//! `HRUST_GRANT` in the crate's `.cargo/config.toml`.
//!
//! A program's leading `// hrust-args: ...` lines give the flags of both
//! runs; `// hrust-server` passes the URL of a local HTTP server as the first
//! argument, `// hrust-tls-server` the `https://` URL of the same server behind
//! TLS with a self-signed certificate for 127.0.0.1, trusted in both runs
//! through `HRUST_TLS_TEST_ROOT` (a test-only variable of
//! `batteries/hrust_tls.rs`). The crates live in `CARGO_TARGET_TMPDIR/cargo-std`;
//! the first build of each needs a few seconds of rustc. `HRUST_ONLY=name` runs
//! only the programs whose path contains `name`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[path = "../../tests/support/http_server.rs"]
mod http_server;

/// The test server behind TLS (rustls) with a fresh self-signed certificate for
/// 127.0.0.1; returns the base URL. The certificate is written to
/// `CARGO_TARGET_TMPDIR/modes-tls-root.pem` (`tls_root`).
fn tls_server() -> String {
    static URL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    URL.get_or_init(|| {
        let ck = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        std::fs::write(tls_root(), ck.cert.pem()).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(ck.key_pair.serialize_der().into());
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![ck.cert.der().clone()], key)
            .unwrap();
        let cfg = std::sync::Arc::new(cfg);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for tcp in l.incoming().flatten() {
                let cfg = cfg.clone();
                std::thread::spawn(move || {
                    use std::io::Write;
                    let conn = match rustls::ServerConnection::new(cfg) {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                    let mut s = rustls::StreamOwned::new(conn, tcp);
                    http_server::handle(&mut s);
                    let _ = s.flush();
                    s.conn.send_close_notify();
                    let _ = s.flush();
                });
            }
        });
        format!("https://127.0.0.1:{}", port)
    })
    .clone()
}

fn tls_root() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("modes-tls-root.pem")
}

struct Out {
    stdout: Vec<u8>,
    stderr: String,
    code: i32,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn programs() -> Vec<String> {
    let mut v = Vec::new();
    for d in ["tests/programs", "examples", "tests/batteries", "tests/modes"] {
        for e in std::fs::read_dir(root().join(d)).unwrap() {
            let p = e.unwrap().path();
            let p = if p.is_dir() { p.join("main.hrs") } else { p };
            if p.is_file() && p.extension().map(|e| e == "hrs").unwrap_or(false) {
                v.push(p.strip_prefix(root()).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    v.retain(|file| match file.as_str() {
        "tests/modes/https_basics.hrs" => cfg!(feature = "tls"),
        "tests/modes/https_disabled.hrs" => !cfg!(feature = "tls"),
        _ => true,
    });
    v.sort();
    if let Ok(only) = std::env::var("HRUST_ONLY") {
        v.retain(|p| p.contains(&only));
    }
    v
}

/// (flags, program arguments) from the header comments.
fn header(file: &str) -> (Vec<String>, Vec<String>) {
    let text = std::fs::read_to_string(root().join(file)).unwrap();
    let mut flags = Vec::new();
    let mut args = Vec::new();
    // a `#!/usr/bin/env -S hrust run --allow-...` line grants its flags too
    if let Some(shebang) = text.lines().next().filter(|l| l.starts_with("#!")) {
        flags.extend(shebang.split_whitespace().filter(|w| w.starts_with("--allow")).map(|s| s.to_string()));
    }
    for line in text.lines().skip_while(|l| l.starts_with("#!")).take_while(|l| l.starts_with("//")) {
        if let Some(f) = line.strip_prefix("// hrust-args:") {
            flags.extend(f.split_whitespace().map(|s| s.to_string()));
        }
        if line.trim() == "// hrust-server" {
            args.push(http_server::server());
        }
        if line.trim() == "// hrust-tls-server" {
            args.push(tls_server());
        }
    }
    (flags, args)
}

/// Run `exe` (the hrust CLI or a compiled program) from the repository root.
fn exec(exe: &Path, pre: &[&str], flags: &[String], file: Option<&str>, args: &[String]) -> Out {
    let out = Command::new(exe)
        .args(pre)
        .args(flags)
        .args(file)
        .args(args)
        .current_dir(root())
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env("HRUST_TLS_TEST_ROOT", tls_root())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out { stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).to_string(), code: out.status.code().unwrap_or(-1) }
}

fn hrust(cmd: &str, flags: &[String], file: &str, args: &[String]) -> Out {
    exec(Path::new(env!("CARGO_BIN_EXE_hrust")), &[cmd], flags, Some(file), args)
}

fn failed(msg: String) -> Out {
    Out { stdout: Vec::new(), stderr: msg, code: -2 }
}

/// A crate or binary name from a file stem (not `std`, a battery, ...).
fn crate_name(stem: &str) -> String {
    let mut s: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if s.is_empty() || s.starts_with(|c: char| c.is_ascii_digit()) || s.starts_with('_') {
        s.insert_str(0, "prog_");
    }
    if matches!(s.as_str(), "std" | "core" | "alloc" | "hrust_rt" | "hrust_std" | "test" | "proc_macro")
        || hrust::batteries::BATTERIES.iter().any(|b| b.0 == s)
    {
        s.insert_str(0, "prog_");
    }
    s
}

fn toml_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Write `text` to `path` unless it already has exactly that content (cargo
/// rebuilds on modification times).
fn put(path: &Path, text: &str) {
    if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
        return;
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The Cargo crate of `file` (a path from the repository root): what a user
/// writes by hand. Returns the crate directory and the binary name.
fn generate(file: &str, flags: &[String]) -> Result<(PathBuf, String), String> {
    let src = std::fs::read_to_string(root().join(file)).map_err(|e| e.to_string())?;
    let read = |p: &Path| {
        let p = root().join(p);
        if p.is_file() {
            std::fs::read_to_string(p).ok()
        } else {
            None
        }
    };
    let prog = hrust::parse_program_with(&src, file, &read).map_err(|d| d.render(file))?;
    let name = crate_name(&Path::new(file).file_stem().unwrap().to_string_lossy());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cargo-std").join(file.replace(['/', '.'], "_"));
    let main_dir = Path::new(file).parent().unwrap();
    let mut remaps: Vec<(String, String)> = Vec::new();
    let mut batteries: Vec<&str> = Vec::new();
    for (i, f) in prog.files.iter().enumerate() {
        if let Some(b) = f.strip_prefix("<batteries>/").and_then(|x| x.strip_suffix(".hrs")) {
            // std_process / std_net are part of hrust-std itself
            if !b.starts_with("std_") && !batteries.contains(&b) {
                batteries.push(hrust::batteries::BATTERIES.iter().find(|x| x.0 == b).ok_or_else(|| format!("unknown battery {}", b))?.0);
            }
            continue;
        }
        let rel = if i == 0 {
            PathBuf::from("main.rs")
        } else {
            Path::new(f).strip_prefix(main_dir).map_err(|_| format!("{} is outside the program's directory", f))?.with_extension("rs")
        };
        let rel = format!("src/{}", rel.to_string_lossy());
        put(&dir.join(&rel), &prog.sources[i]);
        remaps.push((rel, f.clone()));
    }
    let std_dir = root().join("hrust-std");
    let mut manifest = format!(
        "[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n\
         [[bin]]\nname = \"{}\"\npath = \"src/main.rs\"\n\n\
         [dependencies]\nstd = {{ package = \"hrust-std\", path = {} }}\n",
        name,
        name,
        toml_str(&std_dir.to_string_lossy())
    );
    for b in &batteries {
        // the batteries are `hrust-std-<name>` packages, hrust_os is `hrust-os`
        let package = if *b == "hrust_os" { "hrust-os".to_string() } else { format!("hrust-std-{}", b.replace('_', "-")) };
        let features = if *b == "ureq" && cfg!(feature = "tls") { ", features = [\"tls\"]" } else { "" };
        manifest.push_str(&format!(
            "{} = {{ package = \"{}\", path = {}{} }}\n",
            b,
            package,
            toml_str(&std_dir.join(b).to_string_lossy()),
            features
        ));
    }
    // overflow checks as in `hrust run` (Rust's debug semantics)
    manifest.push_str("\n[profile.release]\noverflow-checks = true\n\n[workspace]\n");
    put(&dir.join("Cargo.toml"), &manifest);
    // the grant, the script path (`env::args()[0]`) and `.hrs` file names in panics
    let mut perms = hrust::perms::Permissions::default();
    for f in flags {
        perms.parse_flag(f)?;
    }
    let mut rustflags = vec![toml_str("-A"), toml_str("warnings")];
    for (from, to) in &remaps {
        rustflags.push(toml_str(&format!("--remap-path-prefix={}={}", from, to)));
    }
    // the packages compile copies of batteries/ (scripts/sync-std.py): name
    // their files as the VM does, `<batteries>/NAME.hrs` (later flags win, so
    // the whole-file remaps of the `lib.rs` copies come after the directory)
    rustflags.push(toml_str(&format!("--remap-path-prefix={}=<batteries>", root().join("batteries").display())));
    rustflags.push(toml_str(&format!("--remap-path-prefix={}=<batteries>", std_dir.join("src").display())));
    for p in ["serde_json", "regex", "humantime", "ureq", "hrust_os"] {
        let lib = std_dir.join(p).join("src").join("lib.rs");
        rustflags.push(toml_str(&format!("--remap-path-prefix={}=<batteries>/{}.hrs", lib.display(), p)));
    }
    let config = format!(
        "[env]\nHRUST_GRANT = {}\nHRUST_SCRIPT = {}\n\n[build]\nrustflags = [{}]\n",
        toml_str(&perms.to_flags().join("\n")),
        toml_str(file),
        rustflags.join(", ")
    );
    put(&dir.join(".cargo/config.toml"), &config);
    Ok((dir, name))
}

/// `hrust check`, then `cargo build --release` of the program's crate and the
/// binary run with `args`.
fn cargo_run(file: &str, flags: &[String], args: &[String]) -> Out {
    let check = hrust("check", flags, file, &[]);
    if check.code != 0 {
        return check;
    }
    let (dir, name) = match generate(file, flags) {
        Ok(x) => x,
        Err(e) => return failed(format!("cannot write the crate: {}", e)),
    };
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let target = dir.join("target");
    let out = Command::new(&cargo)
        .args(["build", "--release", "--quiet"])
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .output();
    match out {
        Ok(r) if r.status.success() => {}
        Ok(r) => return failed(format!("cargo build failed in {}:\n{}", dir.display(), String::from_utf8_lossy(&r.stderr))),
        Err(e) => return failed(format!("cannot run {}: {}", cargo, e)),
    }
    let exe = target.join("release").join(format!("{}{}", name, std::env::consts::EXE_SUFFIX));
    exec(&exe, &[], &[], None, args)
}

/// Stderr without Rust's thread ids (`thread 'main' (1234) panicked`), the
/// backtrace note and blank lines.
fn normalize(stderr: &str) -> String {
    let mut out = Vec::new();
    for line in stderr.lines() {
        if line.trim().is_empty() || line.starts_with("note: run with `RUST_BACKTRACE=1`") {
            continue;
        }
        let mut l = line.to_string();
        if let (Some(a), Some(b)) = (l.find("' ("), l.find(") panicked at ")) {
            if a < b && l[a + 3..b].chars().all(|c| c.is_ascii_digit()) {
                l.replace_range(a + 1..b + 1, "");
            }
        }
        out.push(l);
    }
    out.join("\n")
}

#[test]
fn run_equals_cargo_with_hrust_std() {
    if Command::new("cargo").arg("--version").output().is_err() && std::env::var("CARGO").is_err() {
        eprintln!("cargo not found: skipping");
        return;
    }
    let progs = programs();
    assert!(progs.len() >= 60 || std::env::var("HRUST_ONLY").is_ok(), "too few programs: {}", progs.len());
    let queue = Arc::new(Mutex::new(progs.clone()));
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let workers: usize = std::env::var("HRUST_JOBS").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let queue = queue.clone();
        let failures = failures.clone();
        handles.push(std::thread::spawn(move || loop {
            let file = match queue.lock().unwrap().pop() {
                Some(p) => p,
                None => break,
            };
            let (flags, args) = header(&file);
            let run = hrust("run", &flags, &file, &args);
            let native = cargo_run(&file, &flags, &args);
            let mut diffs = Vec::new();
            if run.stdout != native.stdout {
                let (a, b) = (String::from_utf8_lossy(&run.stdout).to_string(), String::from_utf8_lossy(&native.stdout).to_string());
                let k = a.lines().zip(b.lines()).position(|(x, y)| x != y).unwrap_or(a.lines().count().min(b.lines().count()));
                diffs.push(format!(
                    "stdout differs at line {}\n  run:   {}\n  cargo: {}",
                    k + 1,
                    a.lines().nth(k).unwrap_or("<end>"),
                    b.lines().nth(k).unwrap_or("<end>")
                ));
            }
            if run.code != native.code {
                diffs.push(format!("exit code: run {} cargo {}", run.code, native.code));
            }
            let (ea, eb) = (normalize(&run.stderr), normalize(&native.stderr));
            if ea != eb {
                diffs.push(format!("stderr differs\n--- run\n{}\n--- cargo\n{}", ea, eb));
            }
            if !diffs.is_empty() {
                failures.lock().unwrap().push(format!("{} {:?}: {}", file, flags, diffs.join("\n")));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let f = failures.lock().unwrap();
    if !f.is_empty() {
        panic!("{} of {} programs differ between hrust run and cargo with hrust-std:\n\n{}", f.len(), progs.len(), f.join("\n\n"));
    }
    eprintln!("{} programs: hrust run == cargo build with hrust-std (stdout, stderr, exit code)", progs.len());
}
