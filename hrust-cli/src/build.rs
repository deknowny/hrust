//! `hrust build`: the same `.hrs` program compiled by rustc to a native binary.
//!
//! The program is first checked exactly as by `hrust run` (with the same
//! `--allow-*` flags, so H013 and every other error stop the build before
//! rustc). Then a Cargo crate is generated:
//!
//! ```text
//! Cargo.toml              the program: bin `NAME`, deps `std` (the facade) and its batteries
//! .cargo/config.toml      HRUST_GRANT / HRUST_SCRIPT, rustflags (remapped file names)
//! src/main.rs, src/...    the program's files, unchanged, `.hrs` -> `.rs`
//! hrust/src/perms.rs      permission checks, shared with the VM
//! hrust/batteries/        hrust_rt.rs (leaf primitives), hrust_std.rs (std facade),
//!                         std_process.hrs, std_net.hrs, the batteries the program uses,
//!                         and a Cargo.toml directory per crate
//! ```
//!
//! The program's dependency named `std` is the facade crate `hrust_std`
//! (`batteries/hrust_std.rs`), which re-exports std and routes the gated parts
//! through `hrust_rt` with the VM's permission checks; the batteries are the
//! same `.hrs` sources the VM runs. File names are remapped so panics name
//! the `.hrs` files as `hrust run` does.

use std::path::{Path, PathBuf};
use std::process::Command;

use hrust::perms::Permissions;

pub struct Options {
    /// write the crate to this directory and stop
    pub eject: Option<PathBuf>,
    /// run the binary after building it
    pub run: bool,
    /// where to copy the binary (default: `./NAME` unless `run`)
    pub out: Option<PathBuf>,
    /// `--mem-limit` for `--run` (bytes), via `ulimit -v`
    pub mem: Option<u64>,
}

/// A crate or binary name from a file stem.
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
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Write `text` to `path` unless it already has exactly that content (cargo
/// rebuilds on modification times).
fn put(path: &Path, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("cannot create {}: {}", d.display(), e))?;
    }
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {}", path.display(), e))
}

/// The TLS client of `hrust_rt` (feature `tls`): the same crates as hrust-cli's.
const TLS_DEPS: &str =
    "rustls = { version = \"0.23\", optional = true, default-features = false, features = [\"ring\", \"std\", \"tls12\"] }\n\
                        webpki-roots = { version = \"1\", optional = true }";

fn lib_manifest<S: AsRef<str>>(name: &str, lib: &str, deps: &[S]) -> String {
    let mut m = format!(
        "[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[lib]\npath = \"{}\"\n\n[dependencies]\n",
        name, lib
    );
    for d in deps {
        m.push_str(d.as_ref());
        m.push('\n');
    }
    m
}

/// Generate the crate of `file` in `dir`; returns the binary's name.
pub fn generate(file: &str, prog: &hrust::ast::Program, perms: &Permissions, dir: &Path) -> Result<String, String> {
    let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let name = crate_name(&stem);
    let main_dir = Path::new(file).parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut remaps: Vec<(String, String)> = Vec::new();
    let mut used: Vec<&'static str> = Vec::new();
    for (i, f) in prog.files.iter().enumerate() {
        let src = prog.sources.get(i).map(|s| s.as_str()).unwrap_or("");
        if let Some(b) = f.strip_prefix("<batteries>/").and_then(|x| x.strip_suffix(".hrs")) {
            if let Some(b) = hrust::batteries::BATTERIES.iter().find(|x| x.0 == b) {
                if !b.0.starts_with("std_") {
                    used.push(b.0);
                }
            }
            continue;
        }
        let rel = if i == 0 {
            PathBuf::from("main.rs")
        } else {
            match Path::new(f).strip_prefix(&main_dir) {
                Ok(r) => r.with_extension("rs"),
                Err(_) => return Err(format!("module file {} is outside the program's directory", f)),
            }
        };
        let rel_s = format!("src/{}", rel.to_string_lossy().replace('\\', "/"));
        put(&dir.join(&rel_s), src)?;
        remaps.push((rel_s, f.clone()));
    }
    // support crates: leaf primitives, std facade, permissions
    for (path, text) in hrust::batteries::NATIVE_SOURCES {
        put(&dir.join("hrust").join(path), text)?;
    }
    for b in ["std_process", "std_net"] {
        let (_, text) = hrust::batteries::source(b).expect("std overlay battery");
        put(&dir.join(format!("hrust/batteries/{}.hrs", b)), text)?;
    }
    // TLS only when a battery the program uses needs it: other programs build without the registry
    let tls = used.iter().any(|b| hrust::batteries::NATIVE_FEATURES.iter().any(|f| f.0 == *b && f.1 == "tls"));
    let rt_deps: &[&str] = if tls { &[TLS_DEPS] } else { &[] };
    let mut rt = lib_manifest("hrust_rt", "../hrust_rt.rs", rt_deps);
    if tls {
        rt.push_str("\n[features]\n# https:// (batteries/hrust_tls.rs)\ntls = [\"dep:rustls\", \"dep:webpki-roots\"]\n");
    }
    put(&dir.join("hrust/batteries/hrust_rt/Cargo.toml"), &rt)?;
    put(
        &dir.join("hrust/batteries/hrust_std/Cargo.toml"),
        &lib_manifest("hrust_std", "../hrust_std.rs", &["hrust_rt = { path = \"../hrust_rt\" }"]),
    )?;
    // the batteries the program uses, each a crate over the facade
    let std_dep = |up: &str| format!("std = {{ path = \"{}hrust_std\", package = \"hrust_std\" }}", up);
    for b in &used {
        let (_, text) = hrust::batteries::source(b).expect("battery");
        put(&dir.join(format!("hrust/batteries/{}.hrs", b)), text)?;
        let rt_features: Vec<String> =
            hrust::batteries::NATIVE_FEATURES.iter().filter(|f| f.0 == *b).map(|f| format!("\"{}\"", f.1)).collect();
        let mut deps = vec![std_dep("../"), format!("hrust_rt = {{ path = \"../hrust_rt\", features = [{}] }}", rt_features.join(", "))];
        if let Ok(t) = hrust::lexer::lex(text) {
            let (mut names, mut at) = (Vec::new(), Vec::new());
            hrust::batteries::mentioned(&t, &mut names, &mut at);
            for n in names {
                if n != *b && !n.starts_with("std_") {
                    deps.push(format!("{} = {{ path = \"../{}\" }}", n, n));
                }
            }
        }
        put(&dir.join(format!("hrust/batteries/{}/Cargo.toml", b)), &lib_manifest(b, &format!("../{}.hrs", b), &deps))?;
    }
    let mut manifest = format!(
        "[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n\
         [[bin]]\nname = \"{}\"\npath = \"src/main.rs\"\n\n[dependencies]\n{}\n",
        name,
        name,
        std_dep("hrust/batteries/")
    );
    for b in &used {
        manifest.push_str(&format!("{} = {{ path = \"hrust/batteries/{}\" }}\n", b, b));
    }
    // overflow checks as in `hrust run` (Rust's debug semantics)
    manifest.push_str("\n[profile.release]\noverflow-checks = true\n\n[workspace]\n");
    put(&dir.join("Cargo.toml"), &manifest)?;
    let mut flags = vec!["\"-A\"".to_string(), "\"warnings\"".to_string()];
    for (from, to) in &remaps {
        flags.push(toml_str(&format!("--remap-path-prefix={}={}", from, to)));
    }
    flags.push(toml_str("--remap-path-prefix=hrust/batteries=<batteries>"));
    let config = format!(
        "# generated by `hrust build`: the permissions the binary was built with,\n\
         # the script path (`env::args()[0]`), and .hrs file names in panics\n\
         [env]\nHRUST_GRANT = {}\nHRUST_SCRIPT = {}\n\n[build]\nrustflags = [{}]\n",
        toml_str(&perms.to_flags().join("\n")),
        toml_str(file),
        flags.join(", ")
    );
    put(&dir.join(".cargo/config.toml"), &config)?;
    Ok(name)
}

/// Where `hrust build` keeps the crate of `file` (`HRUST_BUILD_DIR`, else the
/// temp directory), one per script path and permissions.
fn cache_dir(file: &str, perms: &Permissions, name: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let root = std::env::var_os("HRUST_BUILD_DIR").map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("hrust-build"));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    hrust::perms::normalize(Path::new(file)).hash(&mut h);
    file.hash(&mut h);
    perms.to_flags().hash(&mut h);
    env!("CARGO_PKG_VERSION").hash(&mut h);
    root.join(format!("{}-{:016x}", name, h.finish()))
}

/// `hrust build`: check, generate, compile (and run). Returns the exit code.
pub fn build(file: &str, prog: &hrust::ast::Program, perms: &Permissions, args: &[String], o: &Options) -> i32 {
    let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let name = crate_name(&stem);
    let dir = match &o.eject {
        Some(d) => d.clone(),
        None => cache_dir(file, perms, &name),
    };
    if let Err(e) = generate(file, prog, perms, &dir) {
        eprintln!("error: {}", e);
        return 2;
    }
    if o.eject.is_some() {
        eprintln!("hrust: crate written to {}; build it with `cargo build --release`", dir.display());
        return 0;
    }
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
        Ok(r) => {
            eprint!("{}", String::from_utf8_lossy(&r.stderr));
            eprintln!("error: rustc failed to build the generated crate in {}", dir.display());
            return 1;
        }
        Err(e) => {
            eprintln!("error: cannot run {}: {} (hrust build needs cargo and rustc)", cargo, e);
            return 2;
        }
    }
    let exe = target.join("release").join(format!("{}{}", name, std::env::consts::EXE_SUFFIX));
    if !o.run || o.out.is_some() {
        let dst = o.out.clone().unwrap_or_else(|| PathBuf::from(format!("{}{}", stem, std::env::consts::EXE_SUFFIX)));
        if let Err(e) = std::fs::copy(&exe, &dst) {
            eprintln!("error: cannot write {}: {}", dst.display(), e);
            return 2;
        }
    }
    if !o.run {
        return 0;
    }
    run_binary(&exe, args, o.mem)
}

/// Run the built binary; with a memory limit, under `ulimit -v` (the limit is
/// set by the launcher: the binary has no limit code and no `unsafe`).
fn run_binary(exe: &Path, args: &[String], mem: Option<u64>) -> i32 {
    let mut cmd = match mem {
        Some(bytes) if cfg!(unix) && bytes != u64::MAX => {
            let mut c = Command::new("sh");
            c.arg("-c").arg(format!("ulimit -v {} && exec \"$0\" \"$@\"", (bytes / 1024).max(1))).arg(exe);
            c
        }
        _ => Command::new(exe),
    };
    cmd.args(args);
    match cmd.status() {
        Ok(s) => exit_code(s),
        Err(e) => {
            eprintln!("error: cannot run {}: {}", exe.display(), e);
            2
        }
    }
}

#[cfg(unix)]
fn exit_code(s: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
}

#[cfg(not(unix))]
fn exit_code(s: std::process::ExitStatus) -> i32 {
    s.code().unwrap_or(1)
}
