//! Sandbox limits: fuel, memory, call depth. Each limit stops the program with
//! a clear error pointing at the `.hrs` line, never crashes the host.

use hrust::vm::Limits;

fn run(file: &str, limits: Limits) -> hrust::Outcome {
    let path = format!("{}/tests/limits/{}", env!("CARGO_MANIFEST_DIR"), file);
    let src = std::fs::read_to_string(&path).unwrap();
    let name = format!("tests/limits/{}", file);
    std::thread::Builder::new()
        .stack_size(512 << 20)
        .spawn(move || {
            let prog = hrust::compile_source_with(&src, &name, &limits.perms).unwrap_or_else(|d| panic!("{}", d.render(&name)));
            hrust::run_program(&prog, &limits, true)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn infinite_loop_runs_out_of_fuel() {
    let out = run(
        "infinite_loop.hrs",
        Limits { fuel: 1_000_000, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    assert_eq!(out.code, hrust::EXIT_FUEL);
    assert_eq!(out.stderr, "error: fuel exhausted (1000000 steps) at tests/limits/infinite_loop.hrs:3:5\n");
}

#[test]
fn runaway_recursion_hits_the_call_depth_limit() {
    let out = run(
        "runaway_recursion.hrs",
        Limits { fuel: 1_000_000_000, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(out.stderr, "error: stack overflow (call depth limit 20000) at tests/limits/runaway_recursion.hrs:2:5\n");
}

#[test]
fn growing_vec_hits_the_memory_limit() {
    let out = run(
        "growing_vec.hrs",
        Limits { fuel: 1_000_000_000, mem: 16 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    assert_eq!(out.code, hrust::EXIT_MEMORY);
    assert_eq!(out.stderr, "error: memory limit exceeded (16777216 bytes) at tests/limits/growing_vec.hrs:5:11\n");
}

#[test]
fn fuel_is_deterministic() {
    let a = run(
        "infinite_loop.hrs",
        Limits { fuel: 12_345, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    let b = run(
        "infinite_loop.hrs",
        Limits { fuel: 12_345, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    assert_eq!(a.stderr, b.stderr);
    assert_eq!(a.code, hrust::EXIT_FUEL);
}

#[test]
fn huge_single_allocation_is_refused() {
    let src = "fn main() { let v = vec![0u8; 1 << 40]; println!(\"{}\", v.len()); }";
    let prog = hrust::compile_source(src, "big.hrs").unwrap();
    let out = hrust::run_program(
        &prog,
        &Limits { fuel: 1_000_000, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
        true,
    );
    assert_eq!(out.code, hrust::EXIT_MEMORY);
}

#[test]
fn deadlock_is_reported() {
    let out = run(
        "deadlock.hrs",
        Limits { fuel: 1_000_000, mem: 64 << 20, perms: Default::default(), snapshot: Default::default(), ..Default::default() },
    );
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(out.stderr, "error: deadlock: every thread is blocked (at tests/limits/deadlock.hrs:5:16)\n");
}

#[test]
fn path_outside_allow_fs_is_an_io_error() {
    let mut perms = hrust::perms::Permissions::default();
    perms.parse_flag("--allow-fs=target").unwrap();
    let out = run("fs_outside.hrs", Limits { fuel: 1_000_000, mem: 64 << 20, perms, snapshot: Default::default(), ..Default::default() });
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "true\n");
    assert!(
        out.stderr.contains("called `Result::unwrap()` on an `Err` value: Custom { kind: PermissionDenied, error: \"hrust: path \\\"Cargo.toml\\\" is outside --allow-fs=\\\"target\\\"\" }"),
        "{}",
        out.stderr
    );
}

#[test]
fn empty_grant_values_are_errors() {
    let mut perms = hrust::perms::Permissions::default();
    assert!(perms.parse_flag("--allow-fs=").is_err());
    assert!(perms.parse_flag("--allow-run=,").is_err());
    assert!(perms.fs.is_none() && perms.run.is_none());
}

#[test]
fn allow_threads_is_rejected_in_v0() {
    let mut perms = hrust::perms::Permissions::default();
    assert!(perms.parse_flag("--allow-threads").is_err());
}

#[test]
fn fs_without_permission_is_rejected_by_check() {
    let src = std::fs::read_to_string(format!("{}/tests/limits/fs_outside.hrs", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let err = hrust::check_source(&src).err().expect("must be rejected");
    assert_eq!(err.code, "H013");
}

/// Overflow panics like a debug build (`rustc -O`, used by the differential
/// tests, wraps instead), also on the specialized 64-bit opcodes.
#[test]
fn integer_overflow_panics_with_location() {
    let out = run("overflow_u64.hrs", Limits::default());
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "start\n");
    assert!(
        out.stderr.starts_with("thread 'main' panicked at tests/limits/overflow_u64.hrs:8:13:\nattempt to subtract with overflow\n"),
        "{}",
        out.stderr
    );
    let out = run("overflow_i64_mul.hrs", Limits::default());
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert!(
        out.stderr.starts_with("thread 'main' panicked at tests/limits/overflow_i64_mul.hrs:7:13:\nattempt to multiply with overflow\n"),
        "{}",
        out.stderr
    );
}

#[test]
fn i32_overflow_panics() {
    let out = run("overflow_i32.hrs", Limits::default());
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2147483647\n");
    assert!(
        out.stderr.starts_with("thread 'main' panicked at tests/limits/overflow_i32.hrs:9:13:\nattempt to add with overflow\n"),
        "{}",
        out.stderr
    );
}

#[test]
fn time_without_permission_is_the_virtual_clock() {
    let mut perms = hrust::perms::Permissions::default();
    perms.parse_flag("--epoch=1518568087").unwrap();
    let out =
        run("virtual_clock.hrs", Limits { fuel: 1_000_000_000, mem: 64 << 20, perms, snapshot: Default::default(), ..Default::default() });
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2018-02-14T00:28:07Z\n2018-02-14T00:28:08.500000000Z\n1.5s 1.5s\n1.5s\n1s 500ms\n");
}

#[test]
fn process_needs_allow_run() {
    let path = format!("{}/tests/limits/process_perm.hrs", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap();
    let err = match hrust::compile_source_with(&src, "process_perm.hrs", &Default::default()) {
        Ok(_) => panic!("std::process without --allow-run was accepted"),
        Err(d) => d,
    };
    assert_eq!(err.code, "H013");
    assert_eq!(err.msg, "`std::process` requires --allow-run");
    assert_eq!((err.pos.line, err.pos.col), (1, 5));
}

#[test]
fn process_outside_allow_run_is_permission_denied() {
    let mut perms = hrust::perms::Permissions::default();
    perms.parse_flag("--allow-run=echo").unwrap();
    let out =
        run("process_perm.hrs", Limits { fuel: 1_000_000_000, mem: 64 << 20, perms, snapshot: Default::default(), ..Default::default() });
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hrust: program \"sh\" is outside --allow-run=\"echo\"\nyes\npath\n");
}

#[test]
fn net_needs_allow_net() {
    let path = format!("{}/tests/limits/net_perm.hrs", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap();
    let err = match hrust::compile_source_with(&src, "net_perm.hrs", &Default::default()) {
        Ok(_) => panic!("std::net without --allow-net was accepted"),
        Err(d) => d,
    };
    assert_eq!(err.code, "H013");
    assert_eq!(err.msg, "`std::net` requires --allow-net");
    assert_eq!((err.pos.line, err.pos.col), (1, 5));
}

#[test]
fn host_outside_allow_net_is_permission_denied() {
    let mut perms = hrust::perms::Permissions::default();
    perms.parse_flag("--allow-net=127.0.0.1").unwrap();
    let out = run("net_perm.hrs", Limits { fuel: 1_000_000_000, mem: 64 << 20, perms, snapshot: Default::default(), ..Default::default() });
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hrust: host \"example.com:80\" is outside --allow-net=\"127.0.0.1\"\n\
         http://example.com/: Connection Failed: Connect error: hrust: host \"example.com:80\" is outside --allow-net=\"127.0.0.1\"\n"
    );
}
