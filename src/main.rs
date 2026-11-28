#![forbid(unsafe_code)]

use std::io::{BufRead, Write};

use hrust::vm::Limits;

const USAGE: &str = "hrust — a Rust subset with a sandboxed bytecode VM

usage:
  hrust run FILE.hrs [--fuel N] [--mem SIZE]
  hrust check FILE.hrs
  hrust repl [--fuel N] [--mem SIZE]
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

fn parse_limits(args: &[String]) -> Result<(Limits, Vec<String>), String> {
    let mut l = Limits::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fuel" => {
                l.fuel = args.get(i + 1).and_then(|s| parse_size(s)).ok_or("--fuel needs a number")?;
                i += 2;
            }
            "--mem" => {
                l.mem = args.get(i + 1).and_then(|s| parse_size(s)).ok_or("--mem needs a size")?;
                i += 2;
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }
    Ok((l, rest))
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
    let (limits, rest) = match parse_limits(&args[1..]) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    match cmd.as_str() {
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
                return match hrust::check_source(&src) {
                    Ok(_) => 0,
                    Err(d) => {
                        eprint!("{}", d.render(&file));
                        1
                    }
                };
            }
            let prog = match hrust::compile_source(&src, &file) {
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
            hrust::run_program(&prog, &limits, false).code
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
                shown = before;
                let last = String::from_utf8_lossy(&out.stdout).into_owned();
                let _ = last;
                shown = out.stdout.len() - (out.stdout.len() - before).min(out.stdout.len());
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
