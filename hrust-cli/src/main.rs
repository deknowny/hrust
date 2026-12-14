#![deny(unsafe_code)]

use std::io::{BufRead, Write};

use hrust::vm::Limits;

mod signals;
#[cfg(feature = "tls")]
mod tls;

const USAGE: &str = "hrust — a Rust subset with a sandboxed bytecode VM

usage:
  hrust run [FLAGS] FILE.hrs [ARGS...]     (also `hrust FILE.hrs`, or a `#!` line)
  hrust check [FLAGS] FILE.hrs
  hrust resume [FLAGS] SNAPSHOT.hsnap [ARGS...]
  hrust repl

limits (none by default): --max-steps N (K/M/G suffixes), --max-memory SIZE (K/M/G)
permissions (off by default): --allow-read[=PATH,...] --allow-write[=PATH,...]
  --allow-net[=HOST,...] --allow-run[=PROG,...] --allow-env[=VAR,...] --allow-time --allow-all (-A)
HTTPS: build with the opt-in Cargo feature `tls`
signals: --handle-signals (deliver HUP, INT and TERM via hrust_os::process::pending_signal)
snapshots: --snapshot-at N (after N steps), --snapshot-on-file PATH (when PATH appears),
  --snapshot-on-signal (Ctrl-C / SIGTERM; press Ctrl-C twice to kill),
  --snapshot-out FILE (default: the script or snapshot path with .hsnap);
  the program stops with exit code 104 and `hrust resume FILE` continues it
native speed: a .hrs program is Rust; compile it with cargo against the hrust-std crate
  (see the README, \"Speed: cargo with hrust-std\")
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
    handle_signals: bool,
}

/// Parse limits and permission flags (before the file); everything after
/// the file goes to the program (`std::env::args`).
fn parse_limits(args: &[String]) -> Result<(Limits, Vec<String>, Extra), String> {
    // a script on the command line is the user's own: no limits unless asked
    // (an embedding engine keeps its defaults)
    let mut l = Limits { fuel: u64::MAX, mem: u64::MAX, ..Limits::default() };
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
            "--max-steps" | "--max-memory" | "--snapshot-at" | "--snapshot-on-file" | "--snapshot-out" => {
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
                } else if name == "--max-steps" {
                    x.fuel_set = true;
                    l.fuel = parse_size(&v).ok_or("--max-steps needs a number of steps (K/M/G suffixes)")?;
                } else {
                    x.mem_set = true;
                    l.mem = parse_size(&v).ok_or("--max-memory needs a size in bytes (K/M/G suffixes)")?;
                }
                i += 1;
            }
            "--handle-signals" => {
                x.handle_signals = true;
                i += 1;
            }
            "--snapshot-on-signal" => {
                x.snap_signal = true;
                i += 1;
            }
            _ => {
                if !l.perms.parse_flag(a)? {
                    if a.starts_with("--") {
                        return Err(unknown_flag(name));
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

/// Every flag `hrust` takes (for suggestions on a typo).
const FLAGS: &[&str] = &[
    "--allow-read",
    "--allow-write",
    "--allow-net",
    "--allow-run",
    "--allow-env",
    "--allow-time",
    "--allow-all",
    "--epoch",
    "--max-steps",
    "--max-memory",
    "--handle-signals",
    "--snapshot-at",
    "--snapshot-on-file",
    "--snapshot-on-signal",
    "--snapshot-out",
];

/// `unknown flag`, with the closest known flag (or the replacement of a removed one).
fn unknown_flag(name: &str) -> String {
    let hint = match name {
        "--allow-fs" => Some("`--allow-read` and/or `--allow-write`".to_string()),
        "--fuel" => Some("`--max-steps`".to_string()),
        "--mem-limit" | "--mem" => Some("`--max-memory`".to_string()),
        _ => FLAGS.iter().map(|f| (distance(name, f), f)).filter(|(d, _)| *d <= 3).min().map(|(_, f)| format!("`{}`", f)),
    };
    match hint {
        Some(h) => format!("unknown flag `{}`; did you mean {}?", name, h),
        None => format!("unknown flag `{}` (see `hrust help`)", name),
    }
}

/// Levenshtein distance.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != b[j])).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = hrust::with_big_stack(move || real_main(args));
    std::process::exit(code);
}

fn real_main(mut args: Vec<String>) -> i32 {
    // `hrust FILE.hrs ARGS...` (and a `#!/usr/bin/env hrust` shebang) is `hrust run`
    if let Some(first) = args.first() {
        let known = ["run", "check", "resume", "repl", "help"];
        if !first.starts_with('-') && !known.contains(&first.as_str()) && std::path::Path::new(first).is_file() {
            args.insert(0, "run".to_string());
        }
    }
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
    if extra.snap_signal && extra.handle_signals {
        eprintln!("error: --handle-signals conflicts with --snapshot-on-signal");
        return 2;
    }
    if extra.handle_signals {
        match signals::install_cooperative() {
            Ok(flag) => limits.host.signal_atomic = Some(flag),
            Err(error) => {
                eprintln!("error: {}", error);
                return 2;
            }
        }
    }
    if extra.snap_signal {
        match signals::install() {
            Ok(flag) => limits.snapshot.signal_atomic = Some(flag),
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
                timeout: None,
            };
            match hrust::resume_program(&bytes, &opts, false) {
                Ok(out) => finish(&out, extra.snap_out.as_deref().unwrap_or(&file)),
                Err(e) => {
                    eprintln!("error: cannot resume {}: {}", file, e);
                    2
                }
            }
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
