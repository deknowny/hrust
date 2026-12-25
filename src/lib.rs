//! hrust: Rust scripts in a sandboxed bytecode VM.
//!
//! The public API is [`engine::Engine`] (compile and run programs with
//! permissions, limits and host functions), [`perms::Permissions`],
//! [`diag::Diag`] (compile errors) and [`syntax`] (the token stream, for
//! tools such as formatters). Items hidden from the documentation are the
//! implementation used by the `hrust` CLI and the tests; they are not covered
//! by semantic versioning and change in any release.
// The private POSIX process bindings are the only exception.
#![deny(unsafe_code)]
// `Diag` carries the source line; boxing it everywhere buys nothing measurable
#![allow(clippy::result_large_err)]

#[doc(hidden)]
pub mod ast;
mod async_host;
#[doc(hidden)]
pub mod batteries;
#[doc(hidden)]
pub mod borrowck;
mod budget;
#[doc(hidden)]
pub mod builtins;
#[doc(hidden)]
pub mod bytecode;
#[doc(hidden)]
pub mod check;
#[doc(hidden)]
pub mod compile;
mod cpu;
pub mod diag;
pub mod engine;
#[doc(hidden)]
pub mod exhaust;
#[doc(hidden)]
pub mod format;
#[path = "../batteries/hrust_fs_ops.rs"]
mod fs_ops;
#[doc(hidden)]
pub mod iter;
#[doc(hidden)]
pub mod lexer;
#[doc(hidden)]
pub mod macros;
#[doc(hidden)]
pub mod mir;
#[doc(hidden)]
pub mod modules;
#[doc(hidden)]
pub mod natives;
#[doc(hidden)]
pub mod ord;
#[doc(hidden)]
pub mod parser;
pub mod perms;
#[path = "../batteries/hrust_process_ops.rs"]
mod process_ops;
#[doc(hidden)]
pub mod snapshot;
#[doc(hidden)]
pub mod specialize;
#[doc(hidden)]
pub mod types;
#[doc(hidden)]
pub mod value;
#[doc(hidden)]
pub mod vm;

/// The tokens of a source file, as the parser sees them (for formatters and
/// highlighters; positions are `line:col`, 1-based).
pub mod syntax {
    pub use crate::diag::Pos;
    pub use crate::lexer::{lex, Tok, Token};
}

use bytecode::Program;
use diag::Diag;
use value::Value;
use vm::{Limits, Sink, TrapKind, Vm};

/// Parse and type-check a single-file program (`mod name;` needs [`check_file`]).
#[doc(hidden)]
pub fn check_source(src: &str) -> Result<check::Checked, Diag> {
    check_file_with(src, "", &perms::Permissions::default())
}

/// Parse and type-check a single-file program with the given permissions (`--allow-*`).
#[doc(hidden)]
pub fn check_source_with(src: &str, perms: &perms::Permissions) -> Result<check::Checked, Diag> {
    check_file_with(src, "", perms)
}

/// Parse and type-check a program whose main file is `file`; `mod name;` loads
/// `name.hrs` or `name/mod.hrs` next to the declaring file.
#[doc(hidden)]
pub fn check_file(src: &str, file: &str) -> Result<check::Checked, Diag> {
    check_file_with(src, file, &perms::Permissions::default())
}

/// [`check_file`] with the given permissions.
#[doc(hidden)]
pub fn check_file_with(src: &str, file: &str, perms: &perms::Permissions) -> Result<check::Checked, Diag> {
    check_with_reader(src, file, perms, &vm::Host::default(), &read_fs)
}

/// Reads module files.
pub type SourceReader<'a> = dyn Fn(&std::path::Path) -> Option<String> + 'a;

fn read_fs(p: &std::path::Path) -> Option<String> {
    if p.is_file() {
        std::fs::read_to_string(p).ok()
    } else {
        None
    }
}

fn check_with_reader(
    src: &str,
    file: &str,
    perms: &perms::Permissions,
    host: &vm::Host,
    read: &SourceReader,
) -> Result<check::Checked, Diag> {
    let prog = parse_program_with(src, file, read)?;
    let mut ck = check::Checker::new();
    ck.perms = perms.clone();
    ck.host_fns = engine::signatures(&host.fns);
    let checked = ck.check_program(&prog).map_err(|d| attach_file(d, &prog.files, &prog.sources))?;
    // type errors of bodies, then borrow errors of the bodies that type-checked
    let mut errors = checked.errors.clone();
    if budget::exceeded() {
        return Err(budget::error(diag::Pos::default()));
    }
    let bodies = mir::build_all(&checked);
    if let Err(d) = borrowck::check(&bodies) {
        errors.push(d.clone());
        errors.extend(d.more);
    }
    if budget::exceeded() {
        return Err(budget::error(diag::Pos::default()));
    }
    let errors: Vec<Diag> = errors
        .into_iter()
        .map(|mut d| {
            d.more.clear();
            attach_file(d, &prog.files, &prog.sources)
        })
        .collect();
    match Diag::many(errors) {
        Some(d) => Err(d),
        None => Ok(checked),
    }
}

/// Parse, check and compile with the given permissions.
#[doc(hidden)]
pub fn compile_source_with(src: &str, file: &str, perms: &perms::Permissions) -> Result<Program, Diag> {
    let ck = check_file_with(src, file, perms)?;
    compile_checked(&ck, file)
}

/// Parse, check and compile to bytecode.
#[doc(hidden)]
pub fn compile_source(src: &str, file: &str) -> Result<Program, Diag> {
    let ck = check_file(src, file)?;
    compile_checked(&ck, file)
}

/// Compile a checked program and run the bytecode passes.
#[doc(hidden)]
pub fn compile_checked(ck: &check::Checked, file: &str) -> Result<Program, Diag> {
    let mut prog = compile::Compiler::new(ck).compile(file)?;
    specialize::run(&mut prog);
    Ok(prog)
}

/// Parse the main file and load the module files it declares.
#[doc(hidden)]
pub fn parse_program_at(src: &str, file: &str) -> Result<ast::Program, Diag> {
    parse_program_with(src, file, &read_fs)
}

/// [`parse_program_at`] reading module files through `read`. Module files are
/// parsed where their `mod name;` is (so `macro_rules!` scope flows into them).
#[doc(hidden)]
pub fn parse_program_with(src: &str, file: &str, read: &SourceReader) -> Result<ast::Program, Diag> {
    let toks = lexer::lex(src)?;
    let mut files = vec![file.to_string()];
    let mut sources = vec![src.to_string()];
    let dir = if file.is_empty() || file.starts_with('<') {
        None
    } else {
        Some(std::path::Path::new(file).parent().map(|p| p.to_path_buf()).unwrap_or_default())
    };
    let r = {
        let mut load = |path: &[String], name: &str, pos: diag::Pos| -> Result<Vec<lexer::Token>, Diag> {
            let d = match &dir {
                Some(d) => path.iter().fold(d.clone(), |d, m| d.join(m)),
                None => return Err(Diag::new("H002", format!("file not found for module `{}` (no source path)", name), pos)),
            };
            let cands = [d.join(format!("{}.hrs", name)), d.join(name).join("mod.hrs")];
            let (p, text) = match cands.iter().find_map(|p| read(p).map(|t| (p.clone(), t))) {
                Some(x) => x,
                None => {
                    return Err(Diag::new(
                        "H002",
                        format!("file not found for module `{}`: expected `{}` or `{}`", name, cands[0].display(), cands[1].display()),
                        pos,
                    ))
                }
            };
            let id = files.len() as u32;
            files.push(p.to_string_lossy().into_owned());
            sources.push(text.clone());
            let toks = lexer::lex_file(&text, id)?;
            parser::check_delims(&toks)?;
            Ok(toks)
        };
        parser::parse_program_loading(toks, Some(&mut load))
    };
    let (mut prog, mut next_id) = r.map_err(|d| attach_file(d, &files, &sources))?;
    // batteries named by the program (and by the batteries it loads)
    let mut wanted = Vec::new();
    let mut std_uses = Vec::new();
    let mut at = Vec::new();
    for (i, text) in sources.iter().enumerate() {
        if let Ok(t) = lexer::lex_file(text, i as u32) {
            batteries::mentioned(&t, &mut wanted, &mut at);
            batteries::std_mentions(&t, &mut std_uses);
        }
    }
    for (name, pos) in &at {
        if let Some((_, cap)) = batteries::BATTERY_CAPS.iter().find(|b| b.0 == *name) {
            prog.caps.push((cap.to_string(), name.to_string(), *pos));
        }
    }
    for (battery, cap, pos) in &std_uses {
        if !wanted.contains(battery) {
            wanted.push(battery);
        }
        let module = batteries::STD_OVERLAYS.iter().find(|o| o.1 == *battery).map(|o| o.0).unwrap_or("");
        prog.caps.push((cap.to_string(), format!("std::{}", module), *pos));
    }
    let mut k = 0;
    while k < wanted.len() {
        let name = wanted[k];
        k += 1;
        let (fname, text) = batteries::source(name).expect("known battery");
        let id = files.len() as u32;
        files.push(fname.to_string());
        sources.push(text.to_string());
        prog.battery_files.push(id);
        let parsed = lexer::lex_file(text, id).and_then(|t| {
            let mut ignore = Vec::new();
            batteries::mentioned(&t, &mut wanted, &mut ignore);
            // std overlays a battery uses (`ureq` on `std::net`): no capability of their own
            let mut uses = Vec::new();
            batteries::std_mentions(&t, &mut uses);
            for (b, _, _) in uses {
                if !wanted.contains(&b) {
                    wanted.push(b);
                }
            }
            parser::parse_items(t, next_id)
        });
        let (items, vis, nid) = parsed.map_err(|d| attach_file(d, &files, &sources))?;
        next_id = nid;
        let pos = diag::Pos { file: id, line: 1, col: 1, ..Default::default() };
        prog.items.push(ast::Item::Mod(ast::ModDecl { name: name.to_string(), pos, items: Some(items), vis, file: id, ext: true }));
    }
    prog.files = files;
    prog.sources = sources;
    Ok(prog)
}

/// Name the module file of an error located in one.
/// Name the file of a diagnostic in a module file and keep the source line
/// it points at (shown under the message, as rustc does).
fn attach_file(mut d: Diag, files: &[String], sources: &[String]) -> Diag {
    d.more = std::mem::take(&mut d.more).into_iter().map(|x| attach_file(x, files, sources)).collect();
    if d.pos.file != 0 && d.file.is_none() {
        d.file = files.get(d.pos.file as usize).cloned();
    }
    if d.line_text.is_none() && d.pos.line > 0 {
        d.line_text = sources.get(d.pos.file as usize).and_then(|src| src.lines().nth(d.pos.line as usize - 1)).map(str::to_string);
    }
    d
}

/// Result of running a program.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// why the run ended
    pub exit: Exit,
    /// the process exit code of [`Outcome::exit`]: the program's own, or
    /// [`EXIT_PANIC`] ... [`EXIT_TIMEOUT`]
    pub code: i32,
    /// `.hsnap` bytes when the run stopped for a snapshot ([`EXIT_SNAPSHOT`])
    pub snapshot: Option<Vec<u8>>,
    /// fuel steps spent by this run
    pub fuel_used: u64,
}

/// Why a run ended. The reason is also the last line of `stderr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Exit {
    /// `main` returned (`0`), returned `Err` (`1`) or called `process::exit(n)`
    Code(i32),
    /// a panic, a stack overflow or a deadlock (exit code 101, as Rust)
    Panic,
    /// the fuel (step) limit ran out (102)
    OutOfFuel,
    /// the memory limit was exceeded (103)
    OutOfMemory,
    /// stopped for a snapshot (104)
    Snapshot,
    /// the wall-time limit was exceeded (105)
    Timeout,
    /// the host interrupt hook stopped the run (106)
    Interrupted,
}

impl Exit {
    /// The process exit code.
    pub fn code(self) -> i32 {
        match self {
            Exit::Code(c) => c,
            Exit::Panic => EXIT_PANIC,
            Exit::OutOfFuel => EXIT_FUEL,
            Exit::OutOfMemory => EXIT_MEMORY,
            Exit::Snapshot => EXIT_SNAPSHOT,
            Exit::Timeout => EXIT_TIMEOUT,
            Exit::Interrupted => EXIT_INTERRUPTED,
        }
    }
}

pub const EXIT_PANIC: i32 = 101;
pub const EXIT_FUEL: i32 = 102;
pub const EXIT_MEMORY: i32 = 103;
/// the program stopped for a snapshot (see [`Outcome::snapshot`])
pub const EXIT_SNAPSHOT: i32 = 104;
/// the wall-time limit was exceeded ([`vm::Limits::timeout`])
pub const EXIT_TIMEOUT: i32 = 105;
/// the host interrupt hook stopped the script
pub const EXIT_INTERRUPTED: i32 = 106;

fn sink(capture: bool) -> Sink {
    if capture {
        Sink::Capture(Vec::new())
    } else {
        Sink::Stdout(std::io::BufWriter::new(std::io::stdout()))
    }
}

/// Execute a compiled program. With `capture`, stdout/stderr are collected
/// into the outcome; otherwise they go to the process streams.
#[doc(hidden)]
pub fn run_program(prog: &Program, limits: &Limits, capture: bool) -> Outcome {
    let mut vm = Vm::new(prog, limits, sink(capture));
    vm.capture_err = capture;
    let r = vm.run_main();
    finish(vm, r, limits)
}

/// Settings for [`resume_program`]; `None` keeps the value stored in the snapshot.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct ResumeOptions {
    pub fuel: Option<u64>,
    pub mem: Option<u64>,
    pub perms: perms::Permissions,
    pub snapshot: vm::SnapshotTrigger,
    pub host: vm::Host,
    /// wall-time limit of the resumed run
    pub timeout: Option<std::time::Duration>,
}

/// Continue a program from `.hsnap` bytes. Permissions are not stored in a
/// snapshot: the resuming side grants them again.
#[doc(hidden)]
pub fn resume_program(bytes: &[u8], opts: &ResumeOptions, capture: bool) -> Result<Outcome, String> {
    let snap = snapshot::parse(bytes)?;
    let read = |p: &std::path::Path| snap.source_of(&p.to_string_lossy());
    let (file, src) = (&snap.files[0].0, &snap.files[0].1);
    let ck = check_with_reader(src, file, &opts.perms, &opts.host, &read).map_err(|d| d.render(file))?;
    let prog = compile_checked(&ck, file).map_err(|d| d.render(file))?;
    let limits = Limits {
        fuel: opts.fuel.unwrap_or(snap.fuel),
        mem: opts.mem.unwrap_or(snap.mem),
        perms: opts.perms.clone(),
        snapshot: opts.snapshot.clone(),
        host: opts.host.clone(),
        timeout: opts.timeout,
    };
    let mut vm = Vm::new(&prog, &limits, sink(capture));
    vm.capture_err = capture;
    vm.restore(&snap)?;
    let r = vm.resume_main();
    Ok(finish(vm, r, &limits))
}

fn finish(mut vm: Vm, r: vm::VResult<Value>, limits: &Limits) -> Outcome {
    let prog = vm.prog;
    let mut exit = Exit::Code(0);
    let mut tail = String::new();
    let mut snapshot = None;
    match r {
        Ok(v) => {
            if prog.main_returns_result {
                if let Value::Enum(1, h) = &v {
                    let t = prog.types[prog.main_err_ty as usize].clone();
                    let e = h.v[0].clone();
                    let s = vm.debug_string(&e, &t).unwrap_or_else(|_| "?".into());
                    tail = format!("Error: {}\n", s);
                    exit = Exit::Code(1);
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
                    exit = Exit::Panic;
                }
                TrapKind::Fuel => {
                    tail = format!("error: fuel exhausted ({} steps) at {}\n", limits.fuel, at);
                    exit = Exit::OutOfFuel;
                }
                TrapKind::Memory => {
                    tail = format!("error: memory limit exceeded ({} bytes) at {}\n", limits.mem, at);
                    exit = Exit::OutOfMemory;
                }
                TrapKind::Timeout => {
                    let ms = limits.timeout.map(|d| d.as_millis()).unwrap_or(0);
                    tail = format!("error: time limit exceeded ({} ms) at {}\n", ms, at);
                    exit = Exit::Timeout;
                }
                TrapKind::Interrupted => {
                    tail = format!("error: interrupted by host at {}\n", at);
                    exit = Exit::Interrupted;
                }
                TrapKind::StackOverflow => {
                    tail = format!("error: stack overflow (call depth limit {}) at {}\n", vm::MAX_FRAMES, at);
                    exit = Exit::Panic;
                }
                TrapKind::Exit(c) => {
                    exit = Exit::Code(c);
                }
                TrapKind::Deadlock => {
                    tail = format!("error: deadlock: every thread is blocked (at {})\n", at);
                    exit = Exit::Panic;
                }
                TrapKind::Block => {
                    tail = format!("error[H900]: internal VM error at {}: unhandled block\n", at);
                    exit = Exit::Panic;
                }
                TrapKind::Snapshot => {
                    snapshot = Some(vm.snapshot());
                    exit = Exit::Snapshot;
                }
                TrapKind::Internal(msg) => {
                    tail = format!("error[H900]: internal VM error at {}: {}\n", at, msg);
                    exit = Exit::Panic;
                }
            }
        }
    }
    vm.flush();
    if snapshot.is_none() && vm.snapshot_pending() {
        tail.push_str("hrust: no snapshot taken: the program never reached a safe point after the request (it was inside a callback or a thread was waiting inside a host call)\n");
    }
    if !tail.is_empty() {
        vm.write_out(&tail, true);
    }
    let stdout = match std::mem::replace(&mut vm.out, Sink::Capture(Vec::new())) {
        Sink::Capture(v) => v,
        Sink::Stdout(_) => Vec::new(),
    };
    let stderr = String::from_utf8_lossy(&vm.err_out).into_owned();
    Outcome { stdout, stderr, exit, code: exit.code(), snapshot, fuel_used: limits.fuel - vm.fuel }
}

/// Run `f` on a thread with a large stack (deep recursion in programs).
#[doc(hidden)]
pub fn with_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(512 << 20).spawn(f).expect("spawn").join().expect("join")
}
