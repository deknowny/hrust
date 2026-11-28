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
            let prog = hrust::compile_source(&src, &name).unwrap_or_else(|d| panic!("{}", d.render(&name)));
            hrust::run_program(&prog, &limits, true)
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn infinite_loop_runs_out_of_fuel() {
    let out = run("infinite_loop.hrs", Limits { fuel: 1_000_000, mem: 64 << 20 });
    assert_eq!(out.code, hrust::EXIT_FUEL);
    assert_eq!(out.stderr, "error: fuel exhausted (1000000 steps) at tests/limits/infinite_loop.hrs:3:5\n");
}

#[test]
fn runaway_recursion_hits_the_call_depth_limit() {
    let out = run("runaway_recursion.hrs", Limits { fuel: 1_000_000_000, mem: 64 << 20 });
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(out.stderr, "error: stack overflow (call depth limit 20000) at tests/limits/runaway_recursion.hrs:2:5\n");
}

#[test]
fn growing_vec_hits_the_memory_limit() {
    let out = run("growing_vec.hrs", Limits { fuel: 1_000_000_000, mem: 16 << 20 });
    assert_eq!(out.code, hrust::EXIT_MEMORY);
    assert_eq!(out.stderr, "error: memory limit exceeded (16777216 bytes) at tests/limits/growing_vec.hrs:5:11\n");
}

#[test]
fn fuel_is_deterministic() {
    let a = run("infinite_loop.hrs", Limits { fuel: 12_345, mem: 64 << 20 });
    let b = run("infinite_loop.hrs", Limits { fuel: 12_345, mem: 64 << 20 });
    assert_eq!(a.stderr, b.stderr);
    assert_eq!(a.code, hrust::EXIT_FUEL);
}

#[test]
fn huge_single_allocation_is_refused() {
    let src = "fn main() { let v = vec![0u8; 1 << 40]; println!(\"{}\", v.len()); }";
    let prog = hrust::compile_source(src, "big.hrs").unwrap();
    let out = hrust::run_program(&prog, &Limits { fuel: 1_000_000, mem: 64 << 20 }, true);
    assert_eq!(out.code, hrust::EXIT_MEMORY);
}

#[test]
fn deadlock_is_reported() {
    let out = run("deadlock.hrs", Limits { fuel: 1_000_000, mem: 64 << 20 });
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert_eq!(out.stderr, "error: deadlock: every thread is blocked (at tests/limits/deadlock.hrs:5:16)\n");
}
