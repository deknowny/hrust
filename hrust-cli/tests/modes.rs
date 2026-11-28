//! Modes: `hrust run` == `hrust build --run`. Every program of
//! `tests/programs`, `examples`, `tests/batteries` and `tests/modes` (the
//! permission matrix: paths, hosts and programs outside the grant, H013,
//! the virtual clock, `env::args`) runs in the VM and as the native binary
//! of the generated crate; stdout, the exit code and stderr must be identical.
//! Stderr is compared after removing what only Rust's runtime prints (thread
//! ids in panic reports, the `RUST_BACKTRACE` note) and blank lines.
//!
//! A program's leading `// hrust-args: ...` lines give the flags of both
//! runs; `// hrust-server` passes the URL of a local HTTP server as the first
//! argument, `// hrust-tls-server` the `https://` URL of the same server behind
//! TLS with a self-signed certificate for 127.0.0.1, trusted in both modes
//! through `HRUST_TLS_TEST_ROOT` (a test-only variable of `batteries/hrust_tls.rs`). The generated crates live in `CARGO_TARGET_TMPDIR/modes`
//! (`HRUST_BUILD_DIR`); the first build of each needs a few seconds of rustc.
//! `HRUST_ONLY=name` runs only the programs whose path contains `name`.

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
    for line in text.lines().take_while(|l| l.starts_with("//")) {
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

fn hrust(cmd: &[&str], flags: &[String], file: &str, args: &[String]) -> Out {
    let out = Command::new(env!("CARGO_BIN_EXE_hrust"))
        .args(cmd)
        .args(flags)
        .arg(file)
        .args(args)
        .current_dir(root())
        .env("HRUST_BUILD_DIR", PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("modes"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env("HRUST_TLS_TEST_ROOT", tls_root())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Out { stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).to_string(), code: out.status.code().unwrap_or(-1) }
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
fn run_equals_build() {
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
            let run = hrust(&["run"], &flags, &file, &args);
            let build = hrust(&["build", "--run"], &flags, &file, &args);
            let mut diffs = Vec::new();
            if run.stdout != build.stdout {
                let (a, b) = (String::from_utf8_lossy(&run.stdout).to_string(), String::from_utf8_lossy(&build.stdout).to_string());
                let k = a.lines().zip(b.lines()).position(|(x, y)| x != y).unwrap_or(a.lines().count().min(b.lines().count()));
                diffs.push(format!(
                    "stdout differs at line {}\n  run:   {}\n  build: {}",
                    k + 1,
                    a.lines().nth(k).unwrap_or("<end>"),
                    b.lines().nth(k).unwrap_or("<end>")
                ));
            }
            if run.code != build.code {
                diffs.push(format!("exit code: run {} build {}", run.code, build.code));
            }
            let (ea, eb) = (normalize(&run.stderr), normalize(&build.stderr));
            if ea != eb {
                diffs.push(format!("stderr differs\n--- run\n{}\n--- build\n{}", ea, eb));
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
        panic!("{} of {} programs differ between run and build:\n\n{}", f.len(), progs.len(), f.join("\n\n"));
    }
    eprintln!("{} programs: hrust run == hrust build --run (stdout, stderr, exit code)", progs.len());
}

/// `--eject` writes a self-contained crate: `cargo build` in it gives the same binary.
#[test]
fn eject_writes_a_crate() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("eject-hello");
    let _ = std::fs::remove_dir_all(&dir);
    let out = hrust(&["build", &format!("--eject={}", dir.display())], &[], "examples/hello.hrs", &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    for f in [
        "Cargo.toml",
        ".cargo/config.toml",
        "src/main.rs",
        "hrust/batteries/hrust_std.rs",
        "hrust/batteries/hrust_rt.rs",
        "hrust/src/perms.rs",
    ] {
        assert!(dir.join(f).is_file(), "{} missing", f);
    }
    let src = std::fs::read_to_string(dir.join("src/main.rs")).unwrap();
    assert_eq!(src, std::fs::read_to_string(root().join("examples/hello.hrs")).unwrap(), "the program is copied unchanged");
}
