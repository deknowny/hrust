#![forbid(unsafe_code)]

use std::io::{BufRead, Write};

use hrust::vm::Limits;

mod build;
mod signals;
#[cfg(feature = "tls")]
mod tls;

const USAGE: &str = "hrust — a Rust subset with a sandboxed bytecode VM

usage:
  hrust run [FLAGS] FILE.hrs [ARGS...]
  hrust check [FLAGS] FILE.hrs
  hrust build [FLAGS] [--run] [--eject[=DIR]] [-o OUT] FILE.hrs [ARGS...]
  hrust resume [FLAGS] SNAPSHOT.hsnap [ARGS...]
  hrust repl [--fuel N] [--mem-limit SIZE]

limits: --fuel N|unlimited (default 1G steps), --mem-limit SIZE (default 256M; K/M/G suffixes)
permissions (off by default): --allow-fs[=PATH,...] --allow-net[=HOST,...] --allow-run[=PROG,...]
  --allow-env --allow-time --allow-threads --allow-all
snapshots: --snapshot-at N (after N steps), --snapshot-on-file PATH (when PATH appears),
  --snapshot-on-signal (Ctrl-C / SIGTERM; press Ctrl-C twice to kill),
  --snapshot-out FILE (default: the script or snapshot path with .hsnap);
  the program stops with exit code 104 and `hrust resume FILE` continues it
build: compiles the same program with rustc (through cargo) to a native binary ./NAME;
  --run runs it (--mem-limit via `ulimit -v`), --eject[=DIR] writes the Cargo crate only
";

fn parse_size(s: &str) -> Option<u64> {
    let (num, mul) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1u64 << 10),
        'M' | 'm' => (&s[..s.len() - 1], 1u64 << 20),
        'G' | 'g' => (&s[..s.len() - 1], 1u64 << 30),
        _ => (s, 1),
    };
    num.replace('_', "").parse::<u64>().ok().map(|n| n.saturating_mul(mul))
}

/// Flags that are not part of `Limits`.
#[derive(Default)]
struct Extra {
    fuel_set: bool,
    mem_set: bool,
    snap_out: Option<String>,
    snap_signal: bool,
    /// `hrust build` flags
    run: bool,
    eject: Option<String>,
    out: Option<String>,
}

/// Parse limits and permission flags (before the file); everything after
/// the file goes to the program (`std::env::args`).
fn parse_limits(args: &[String]) -> Result<(Limits, Vec<String>, Extra), String> {
    let mut l = Limits::default();
    let mut x = Extra::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if !rest.is_empty() {
            rest.push(args[i].clone());
            i += 1;
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a, None),
        };
        match name {
            "--run" => {
                x.run = true;
                i += 1;
            }
            "--eject" => {
                x.eject = Some(inline.unwrap_or_default());
                i += 1;
            }
            "-o" | "--out" => {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().ok_or(format!("{} needs a path", name))?
                    }
                };
                x.out = Some(v);
                i += 1;
            }
            "--fuel" | "--mem" | "--mem-limit" | "--snapshot-at" | "--snapshot-on-file" | "--snapshot-out" => {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().ok_or(format!("{} needs a value", name))?
                    }
                };
                if name == "--snapshot-at" {
                    l.snapshot.at = Some(parse_size(&v).ok_or("--snapshot-at needs a number of steps")?);
                } else if name == "--snapshot-on-file" {
                    l.snapshot.file = Some(std::path::PathBuf::from(v));
                } else if name == "--snapshot-out" {
                    x.snap_out = Some(v);
                } else if name == "--fuel" {
                    x.fuel_set = true;
                    l.fuel = if v == "unlimited" { u64::MAX } else { parse_size(&v).ok_or("--fuel needs a number or `unlimited`")? };
                } else {
                    x.mem_set = true;
                    l.mem = if v == "unlimited" { u64::MAX } else { parse_size(&v).ok_or("--mem-limit needs a size")? };
                }
                i += 1;
            }
            "--snapshot-on-signal" => {
                x.snap_signal = true;
                i += 1;
            }
            _ => {
                if !l.perms.parse_flag(a)? {
                    if a.starts_with("--") {
                        return Err(format!("unknown flag `{}`", a));
                    }
                    rest.push(args[i].clone());
                }
                i += 1;
            }
        }
    }
    l.perms.args = rest.clone();
    #[cfg(feature = "tls")]
    {
        l.host = tls::host();
    }
    Ok((l, rest, x))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = hrust::with_big_stack(move || real_main(args));
    std::process::exit(code);
}

fn real_main(args: Vec<String>) -> i32 {
    let cmd = match args.first() {
        Some(c) => c.clone(),
        None => {
            eprint!("{}", USAGE);
            return 2;
        }
    };
    let (mut limits, rest, extra) = match parse_limits(&args[1..]) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    if cmd != "build" && (extra.run || extra.eject.is_some() || extra.out.is_some()) {
        eprintln!("error: --run, --eject and -o are flags of `hrust build`");
        return 2;
    }
    if extra.snap_signal {
        match signals::install() {
            Ok(flag) => limits.snapshot.flag = Some(flag),
            Err(e) => {
                eprintln!("error: {}", e);
                return 2;
            }
        }
    }
    match cmd.as_str() {
        "resume" => {
            let file = match rest.first() {
                Some(f) => f.clone(),
                None => {
                    eprint!("{}", USAGE);
                    return 2;
                }
            };
            let bytes = match std::fs::read(&file) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("error: cannot read {}: {}", file, e);
                    return 2;
                }
            };
            let opts = hrust::ResumeOptions {
                fuel: extra.fuel_set.then_some(limits.fuel),
                mem: extra.mem_set.then_some(limits.mem),
                perms: limits.perms.clone(),
                snapshot: limits.snapshot.clone(),
                host: limits.host.clone(),
            };
            match hrust::resume_program(&bytes, &opts, false) {
                Ok(out) => finish(&out, extra.snap_out.as_deref().unwrap_or(&file)),
                Err(e) => {
                    eprintln!("error: cannot resume {}: {}", file, e);
                    2
                }
            }
        }
        "build" => {
            let file = match rest.first() {
                Some(f) => f.clone(),
                None => {
                    eprint!("{}", USAGE);
                    return 2;
                }
            };
            let src = match std::fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: cannot read {}: {}", file, e);
                    return 2;
                }
            };
            // the same check as `hrust run`, with the same permissions: errors stop the build before rustc
            if let Err(d) = hrust::check_file_with(&src, &file, &limits.perms) {
                eprint!("{}", d.render(&file));
                return 1;
            }
            let prog = match hrust::parse_program_at(&src, &file) {
                Ok(p) => p,
                Err(d) => {
                    eprint!("{}", d.render(&file));
                    return 1;
                }
            };
            let stem = std::path::Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let opts = build::Options {
                eject: extra.eject.clone().map(|d| std::path::PathBuf::from(if d.is_empty() { format!("{}-crate", stem) } else { d })),
                run: extra.run,
                out: extra.out.clone().map(std::path::PathBuf::from),
                mem: extra.mem_set.then_some(limits.mem),
            };
            build::build(&file, &prog, &limits.perms, &rest[1..], &opts)
        }
        "run" | "check" => {
            let file = match rest.first() {
                Some(f) => f.clone(),
                None => {
                    eprint!("{}", USAGE);
                    return 2;
                }
            };
            let src = match std::fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: cannot read {}: {}", file, e);
                    return 2;
                }
            };
            if cmd == "check" {
                return match hrust::check_file_with(&src, &file, &limits.perms) {
                    Ok(_) => 0,
                    Err(d) => {
                        eprint!("{}", d.render(&file));
                        1
                    }
                };
            }
            let prog = match hrust::compile_source_with(&src, &file, &limits.perms) {
                Ok(p) => p,
                Err(d) => {
                    eprint!("{}", d.render(&file));
                    return 1;
                }
            };
            if std::env::var("HRUST_DUMP").is_ok() {
                for (i, f) in prog.funcs.iter().enumerate() {
                    eprintln!("fn #{} {} params={} regs={}", i, f.name, f.nparams, f.nregs);
                    for (k, op) in f.code.iter().enumerate() {
                        eprintln!("  {:4} {:?}", k, op);
                    }
                }
            }
            let out = hrust::run_program(&prog, &limits, false);
            let snap = extra.snap_out.clone().unwrap_or_else(|| default_snap_path(&file));
            finish(&out, &snap)
        }
        "repl" => repl(limits),
        "-h" | "--help" | "help" => {
            print!("{}", USAGE);
            0
        }
        "--version" | "-V" => {
            println!("hrust {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprint!("{}", USAGE);
            2
        }
    }
}

fn default_snap_path(file: &str) -> String {
    std::path::Path::new(file).with_extension("hsnap").to_string_lossy().into_owned()
}

/// Save the snapshot, if the run stopped for one.
fn finish(out: &hrust::Outcome, snap_path: &str) -> i32 {
    if let Some(bytes) = &out.snapshot {
        if let Err(e) = std::fs::write(snap_path, bytes) {
            eprintln!("error: cannot write snapshot {}: {}", snap_path, e);
            return 2;
        }
        eprintln!("hrust: snapshot saved to {} after {} steps; continue with `hrust resume {}`", snap_path, out.fuel_used, snap_path);
    }
    out.code
}

/// REPL: items accumulate; statements accumulate in `main`. Every input
/// re-runs the whole session (the VM is deterministic) and prints only the
/// new output. A trailing expression is shown with `{:?}`.
fn repl(limits: Limits) -> i32 {
    let stdin = std::io::stdin();
    let mut items: Vec<String> = Vec::new();
    let mut stmts: Vec<String> = Vec::new();
    let mut shown = 0usize;
    let mut buf = String::new();
    println!("hrust {} repl — :help for commands", env!("CARGO_PKG_VERSION"));
    loop {
        print!("{}", if buf.is_empty() { ">> " } else { ".. " });
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                println!();
                return 0;
            }
            Ok(_) => {}
            Err(_) => return 1,
        }
        let t = line.trim();
        if buf.is_empty() {
            match t {
                ":q" | ":quit" | ":exit" => return 0,
                ":help" => {
                    println!(":quit  exit\n:reset forget everything\n:code  show the session program");
                    continue;
                }
                ":reset" => {
                    items.clear();
                    stmts.clear();
                    shown = 0;
                    continue;
                }
                ":code" => {
                    println!("{}", session(&items, &stmts, None));
                    continue;
                }
                "" => continue,
                _ => {}
            }
        }
        buf.push_str(&line);
        if !balanced(&buf) {
            continue;
        }
        let input = std::mem::take(&mut buf);
        let trimmed = input.trim().to_string();
        let is_item = ["fn ", "struct ", "enum ", "impl ", "use ", "const ", "#[", "pub "].iter().any(|k| trimmed.starts_with(k));
        let (cand_items, cand_stmts, show) = if is_item {
            let mut it = items.clone();
            it.push(trimmed.clone());
            (it, stmts.clone(), None)
        } else if trimmed.ends_with(';') || trimmed.ends_with('}') {
            let mut st = stmts.clone();
            st.push(trimmed.clone());
            (items.clone(), st, None)
        } else {
            (items.clone(), stmts.clone(), Some(trimmed.clone()))
        };
        let src = session(&cand_items, &cand_stmts, show.as_deref());
        let prog = match hrust::compile_source(&src, "<repl>") {
            Ok(p) => p,
            Err(d) => {
                // a bare expression that is not Debug: retry as a statement
                if show.is_some() {
                    let mut st = stmts.clone();
                    st.push(format!("{};", trimmed));
                    let src2 = session(&items, &st, None);
                    if let Ok(p) = hrust::compile_source(&src2, "<repl>") {
                        let out = hrust::run_program(&p, &limits, true);
                        emit_new(&out, &mut shown);
                        if out.code == 0 {
                            stmts = st;
                        }
                        continue;
                    }
                }
                eprint!("{}", d.render("<repl>"));
                continue;
            }
        };
        let out = hrust::run_program(&prog, &limits, true);
        let before = shown;
        emit_new(&out, &mut shown);
        if out.code == 0 {
            items = cand_items;
            stmts = cand_stmts;
            if show.is_some() {
                // the shown value is not part of the session output
                let _ = before;
                shown = recompute_shown(&items, &stmts, &limits);
            }
        } else {
            shown = recompute_shown(&items, &stmts, &limits);
        }
    }
}

fn recompute_shown(items: &[String], stmts: &[String], limits: &Limits) -> usize {
    match hrust::compile_source(&session(items, stmts, None), "<repl>") {
        Ok(p) => hrust::run_program(&p, limits, true).stdout.len(),
        Err(_) => 0,
    }
}

fn emit_new(out: &hrust::Outcome, shown: &mut usize) {
    if out.stdout.len() > *shown {
        let _ = std::io::stdout().write_all(&out.stdout[*shown..]);
        let _ = std::io::stdout().flush();
    }
    *shown = out.stdout.len();
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
}

fn session(items: &[String], stmts: &[String], show: Option<&str>) -> String {
    let mut s = String::new();
    for i in items {
        s.push_str(i);
        s.push('\n');
    }
    s.push_str("fn main() {\n");
    for st in stmts {
        s.push_str(st);
        s.push('\n');
    }
    if let Some(e) = show {
        s.push_str(&format!("println!(\"{{:?}}\", {});\n", e));
    }
    s.push_str("}\n");
    s
}

fn balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut prev = ' ';
    for c in s.chars() {
        if in_str {
            if c == '"' && prev != '\\' {
                in_str = false;
            }
        } else {
            match c {
                '"' => in_str = true,
                '{' | '(' | '[' => depth += 1,
                '}' | ')' | ']' => depth -= 1,
                _ => {}
            }
        }
        prev = c;
    }
    depth <= 0 && !in_str
}
