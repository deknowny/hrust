//! hrust — a Rust subset with a sandboxed bytecode VM.
#![forbid(unsafe_code)]

pub mod ast;
pub mod builtins;
pub mod bytecode;
pub mod check;
pub mod compile;
pub mod diag;
pub mod exhaust;
pub mod format;
pub mod iter;
pub mod lexer;
pub mod modules;
pub mod natives;
pub mod parser;
pub mod perms;
pub mod types;
pub mod value;
pub mod vm;

use bytecode::Program;
use diag::Diag;
use value::Value;
use vm::{Limits, Sink, TrapKind, Vm};

/// Parse and type-check a single-file program (`mod name;` needs [`check_file`]).
pub fn check_source(src: &str) -> Result<check::Checked, Diag> {
    check_file_with(src, "", &perms::Permissions::default())
}

/// Parse and type-check a single-file program with the given permissions (`--allow-*`).
pub fn check_source_with(src: &str, perms: &perms::Permissions) -> Result<check::Checked, Diag> {
    check_file_with(src, "", perms)
}

/// Parse and type-check a program whose main file is `file`; `mod name;` loads
/// `name.hrs` or `name/mod.hrs` next to the declaring file.
pub fn check_file(src: &str, file: &str) -> Result<check::Checked, Diag> {
    check_file_with(src, file, &perms::Permissions::default())
}

/// [`check_file`] with the given permissions.
pub fn check_file_with(src: &str, file: &str, perms: &perms::Permissions) -> Result<check::Checked, Diag> {
    let prog = parse_program_at(src, file)?;
    let mut ck = check::Checker::new();
    ck.perms = perms.clone();
    ck.check_program(&prog).map_err(|d| attach_file(d, &prog.files))
}

/// Parse, check and compile with the given permissions.
pub fn compile_source_with(src: &str, file: &str, perms: &perms::Permissions) -> Result<Program, Diag> {
    let ck = check_file_with(src, file, perms)?;
    compile::Compiler::new(&ck).compile(file)
}

/// Parse, check and compile to bytecode.
pub fn compile_source(src: &str, file: &str) -> Result<Program, Diag> {
    let ck = check_file(src, file)?;
    compile::Compiler::new(&ck).compile(file)
}

/// Parse the main file and load the module files it declares.
pub fn parse_program_at(src: &str, file: &str) -> Result<ast::Program, Diag> {
    let toks = lexer::lex(src)?;
    let (mut prog, mut next) = parser::parse_program(toks)?;
    let mut files = vec![file.to_string()];
    let dir = if file.is_empty() || file.starts_with('<') {
        None
    } else {
        Some(std::path::Path::new(file).parent().map(|p| p.to_path_buf()).unwrap_or_default())
    };
    load_modules(&mut prog.items, dir.as_deref(), &mut files, &mut next).map_err(|d| attach_file(d, &files))?;
    prog.files = files;
    Ok(prog)
}

fn load_modules(
    items: &mut [ast::Item],
    dir: Option<&std::path::Path>,
    files: &mut Vec<String>,
    next: &mut ast::NodeId,
) -> Result<(), Diag> {
    for it in items.iter_mut() {
        if let ast::Item::Mod(m) = it {
            if m.items.is_none() {
                let d = match dir {
                    Some(d) => d,
                    None => return Err(Diag::new("H002", format!("file not found for module `{}` (no source path)", m.name), m.pos)),
                };
                let cands = [d.join(format!("{}.hrs", m.name)), d.join(&m.name).join("mod.hrs")];
                let path = match cands.iter().find(|p| p.is_file()) {
                    Some(p) => p.clone(),
                    None => {
                        return Err(Diag::new(
                            "H002",
                            format!(
                                "file not found for module `{}`: expected `{}` or `{}`",
                                m.name,
                                cands[0].display(),
                                cands[1].display()
                            ),
                            m.pos,
                        ))
                    }
                };
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| Diag::new("H002", format!("cannot read `{}`: {}", path.display(), e), m.pos))?;
                let id = files.len() as u32;
                files.push(path.to_string_lossy().into_owned());
                let toks = lexer::lex_file(&text, id)?;
                let (inner, vis, n) = parser::parse_items(toks, *next)?;
                *next = n;
                m.items = Some(inner);
                m.vis = vis;
            }
            let child = dir.map(|d| d.join(&m.name));
            load_modules(m.items.as_mut().unwrap(), child.as_deref(), files, next)?;
        }
    }
    Ok(())
}

/// Name the module file of an error located in one.
fn attach_file(mut d: Diag, files: &[String]) -> Diag {
    if d.pos.file != 0 && d.file.is_none() {
        d.file = files.get(d.pos.file as usize).cloned();
    }
    d
}

/// Result of running a program.
pub struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub code: i32,
}

pub const EXIT_PANIC: i32 = 101;
pub const EXIT_FUEL: i32 = 102;
pub const EXIT_MEMORY: i32 = 103;
pub const EXIT_DENIED: i32 = 104;

/// Execute a compiled program. With `capture`, stdout/stderr are collected
/// into the outcome; otherwise they go to the process streams.
pub fn run_program(prog: &Program, limits: &Limits, capture: bool) -> Outcome {
    let sink = if capture { Sink::Capture(Vec::new()) } else { Sink::Stdout(std::io::BufWriter::new(std::io::stdout())) };
    let mut vm = Vm::new(prog, limits, sink);
    vm.capture_err = capture;
    let r = vm.run_main();
    let mut code = 0;
    let mut tail = String::new();
    match r {
        Ok(v) => {
            if prog.main_returns_result {
                if let Value::Enum(1, h) = &v {
                    let t = prog.types[prog.main_err_ty as usize].clone();
                    let e = h.v[0].clone();
                    let s = vm.debug_string(&e, &t).unwrap_or_else(|_| "?".into());
                    tail = format!("Error: {}\n", s);
                    code = 1;
                }
            }
        }
        Err(t) => {
            let at = match t.pos {
                Some(p) => format!("{}:{}:{}", prog.files.get(p.file as usize).unwrap_or(&prog.file), p.line, p.col),
                None => prog.file.clone(),
            };
            match t.kind {
                TrapKind::Panic(msg) => {
                    tail = format!("thread 'main' panicked at {}:\n{}\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n", at, msg);
                    code = EXIT_PANIC;
                }
                TrapKind::Fuel => {
                    tail = format!("error: fuel exhausted ({} steps) at {}\n", limits.fuel, at);
                    code = EXIT_FUEL;
                }
                TrapKind::Memory => {
                    tail = format!("error: memory limit exceeded ({} bytes) at {}\n", limits.mem, at);
                    code = EXIT_MEMORY;
                }
                TrapKind::StackOverflow => {
                    tail = format!("error: stack overflow (call depth limit {}) at {}\n", vm::MAX_FRAMES, at);
                    code = EXIT_PANIC;
                }
                TrapKind::Exit(c) => {
                    code = c;
                }
                TrapKind::Denied(msg) => {
                    tail = format!("error: permission denied: {} (at {})\n", msg, at);
                    code = EXIT_DENIED;
                }
                TrapKind::Deadlock => {
                    tail = format!("error: deadlock: every thread is blocked (at {})\n", at);
                    code = EXIT_PANIC;
                }
                TrapKind::Block => {
                    tail = format!("error[H900]: internal VM error at {}: unhandled block\n", at);
                    code = EXIT_PANIC;
                }
                TrapKind::Internal(msg) => {
                    tail = format!("error[H900]: internal VM error at {}: {}\n", at, msg);
                    code = EXIT_PANIC;
                }
            }
        }
    }
    vm.flush();
    if !tail.is_empty() {
        vm.write_out(&tail, true);
    }
    let stdout = match std::mem::replace(&mut vm.out, Sink::Capture(Vec::new())) {
        Sink::Capture(v) => v,
        Sink::Stdout(_) => Vec::new(),
    };
    let stderr = String::from_utf8_lossy(&vm.err_out).into_owned();
    Outcome { stdout, stderr, code }
}

/// Run `f` on a thread with a large stack (deep recursion in programs).
pub fn with_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(512 << 20).spawn(f).expect("spawn").join().expect("join")
}
