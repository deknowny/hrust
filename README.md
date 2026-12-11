# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**hrust** ("хруст", `.hrs` files) is a subset of Rust that runs instantly in a sandboxed bytecode VM: every valid hrust program is a valid Rust program with the same output.

hrust is an interpreter. When a program needs native speed, compile the same `.hrs` with cargo against the [`hrust-std`](hrust-std) crate, which gives it the std and the batteries it sees under `hrust run` ([below](#speed-cargo-with-hrust-std)).

```rust
// examples/word_count.hrs
use std::collections::HashMap;

fn main() {
    let text = "the quick brown fox jumps over the lazy dog the fox";
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }
    let mut by_count: Vec<(&str, usize)> = counts.into_iter().collect();
    by_count.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    for (word, n) in by_count.iter().take(3) {
        println!("{:>5} {}", word, n);
    }
}
```

```console
$ hrust run examples/word_count.hrs
  the 3
  fox 2
brown 1
```

The same file compiled with `rustc` prints exactly the same — CI checks this for every test program.

## Install

```sh
cargo install --git https://github.com/deknowny/hrust hrust-cli
```

The core library (`hrust`) has no dependencies besides the Rust standard library. The CLI (`hrust-cli`, binary `hrust`) uses `signal-hook` for Ctrl-C → snapshot (feature `signals`) and rustls with Mozilla's roots for `https://` (feature `tls`, [batteries/hrust_tls.rs](batteries/hrust_tls.rs): hrust has no TLS of its own); build it with `--no-default-features` to drop them. The binary needs no toolchain at run time.

## Usage

```sh
hrust run [FLAGS] FILE.hrs [ARGS...]   # check, compile to bytecode, run
hrust check [FLAGS] FILE.hrs           # type-check only: every error with line:col, as rustc
hrust resume [FLAGS] SNAPSHOT.hsnap               # continue a program from a snapshot
hrust repl                                          # interactive session
```

Flags: `--fuel N|unlimited`, `--mem-limit SIZE`, `--allow-fs[=PATH]`, `--allow-net[=HOST]`, `--allow-run[=PROG]`, `--allow-env`, `--allow-time`, `--epoch SECS`, `--allow-all`.
Snapshots: `--snapshot-at N` (after N steps), `--snapshot-on-signal` (Ctrl-C or SIGTERM; a second Ctrl-C kills), `--snapshot-on-file PATH` (when PATH appears; for embedding and Windows), `--snapshot-out FILE`. The program stops at the next safe point, its whole state goes to a `.hsnap` file and `hrust resume FILE.hsnap` continues it with exactly the output an uninterrupted run would give.

Limitation: a safe point is a loop header or function entry of the main thread outside callbacks, so a loop that runs entirely inside a callback (`v.iter().map(f).sum()` with a closure in a variable) cannot be snapshotted until it returns; hrust then says no snapshot was taken. Chains fused by the compiler (P5: a range, `map`/`filter` with closure literals, then `sum`/`count`/`fold`/`for_each`) are plain loops and can be snapshotted.

```console
$ hrust run --snapshot-on-signal long.hrs
at 0 sum=0
^Chrust: snapshot saved to long.hsnap after 690545819 steps; continue with `hrust resume long.hsnap`
$ hrust resume long.hsnap
at 50000000 sum=4979410707925499968
...
done sum=9818759198929703296
```

Exit codes: the program's own (0, 101 on panic like Rust, `process::exit(n)`), 1 check error, 102 fuel exhausted, 103 memory limit, 104 stopped for a snapshot, 105 wall-time limit (embedding).

For child processes, streaming pipes, advisory locks, and atomic publication, see
[process and file operations](docs/process-io.md).

To run programs inside an application — host functions, permissions and limits per engine — see [docs/embedding.md](docs/embedding.md).

## What v0 supports

- `fn`, `let` (with patterns, `let … else`), `const`, nested `fn`
- `struct` (named, tuple, unit), `enum` with data, `impl` blocks: methods (`self`, `&self`, `&mut self`) and associated functions
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]`, `impl Display`, `impl Default`, `impl From<T>` (used by `?` and `.into()`), `impl Iterator`
- every syntax error reported, with rustc's recovery (all positions and messages checked against rustc in `tests/check`)
- borrow checker at `check` time (NLL-style: moves, borrow conflicts, dangling references; same verdict as rustc on the test corpus)
- modules: `mod` (inline and `mod name;` → `name.hrs`), `use`, `pub`, `crate::`/`self::`/`super::`, re-exports
- traits: default methods, supertraits, impls for any type, blanket impls, `Box<dyn Trait>` / `&dyn Trait`; generic `fn`, `struct`, `enum`, `impl` with bounds and `where` (monomorphized, as rustc does)
- `match` with guards, or-patterns, ranges, `@` bindings, struct/tuple/slice patterns; `if let`, `while let`, `matches!`
- `loop` (with `break value`), `while`, `for` over ranges, collections and iterators; labels
- closures (`move`, `Fn`/`FnMut`, `impl Fn` arguments and returns, `Box<dyn Fn>`)
- `Rc`, `Weak`, `RefCell`, `Cell` with Rust's strong/weak counts
- threads as deterministic fibers: `thread::spawn` / `scope` / `sleep`, `Arc`, `Mutex`, `RwLock`, atomics, `mpsc` channels, `Duration`
- `Option`, `Result`, `?`; `Vec`, `VecDeque`, `HashMap`, `HashSet`, `BTreeMap`, `BTreeSet`, `String`/`&str` with their common methods
- lazy iterator adapters (`map`, `filter`, `zip`, `enumerate`, `rev`, `flat_map`, `peekable`, `scan`, …) and consumers (`collect`, `sum`, `fold`, `min_by_key`, …)
- `println!`, `print!`, `eprintln!`, `format!`, `write!`, `vec!`, `panic!`, `assert!`, `assert_eq!`, `unreachable!`, `todo!` — full format specs (`{:>8.2}`, `{:#?}`, `{:08b}`, `{name}`, …)
- panics with Rust's messages and `file:line:col` (unwrap on `None`, index out of bounds, overflow, division by zero, …)

- type aliases (`type Result<T> = std::result::Result<T, E>;`), manual `impl Debug`
- batteries — crates written in the hrust subset, under the real crates' names and with their output: `serde_json`, `regex`, `humantime`, `ureq`, and `std::process` / `std::net` ([spec §6.1](docs/spec-v0.md#61-batteries))

- `macro_rules!`: several rules, fragments (`expr`, `ident`, `ty`, `tt`, `literal`, `block`, `pat`, …), repetitions, recursion, hygiene, textual scope through modules and `#[macro_use]`

Not yet: async; I/O beyond stdout/stderr only through permissions (files, env, time, processes).
The full list, and what `check` rejects, is in the [specification](docs/spec-v0.md).

## Speed: cargo with hrust-std

hrust has one mode, the interpreter: isolation for untrusted code, fuel and memory limits (`--fuel N|unlimited`, `--mem-limit SIZE`), determinism, permissions enforced by the VM with nothing to bypass them (no `unsafe`, no external crates).

For speed there is no hrust command: a `.hrs` program *is* Rust, so it is compiled by rustc as an ordinary Cargo crate, unchanged. The only difference from a plain Rust crate is its `std`: the crate depends on [`hrust-std`](hrust-std) **under the name `std`**, so `std::fs`, `std::net`, `std::process`, `env::args`, the clock and `thread::sleep` behave as under `hrust run` (the same permission checks, the same virtual clock), and the batteries are the same `batteries/*.hrs` sources the VM runs, as crates:

| the program uses | dependency line |
|---|---|
| std (always) | `std = { package = "hrust-std", git = "https://github.com/deknowny/hrust" }` |
| `serde_json::` | `serde_json = { package = "hrust-std-serde-json", git = "https://github.com/deknowny/hrust" }` |
| `regex::` | `regex = { package = "hrust-std-regex", git = "https://github.com/deknowny/hrust" }` |
| `humantime::` | `humantime = { package = "hrust-std-humantime", git = "https://github.com/deknowny/hrust" }` |
| `ureq::` | `ureq = { package = "hrust-std-ureq", git = "https://github.com/deknowny/hrust" }` (TLS: rustls) |

`std::process` and `std::net` are part of `hrust-std` itself. A program `tool.hrs` with its modules:

```text
tool/
  Cargo.toml
  .cargo/config.toml
  src/main.rs          tool.hrs, unchanged
  src/util.rs          util.hrs (`mod util;`): rustc looks for `.rs` files
```

```toml
# Cargo.toml
[package]
name = "tool"
version = "0.1.0"
edition = "2021"

[dependencies]
std = { package = "hrust-std", git = "https://github.com/deknowny/hrust" }
serde_json = { package = "hrust-std-serde-json", git = "https://github.com/deknowny/hrust" }

[profile.release]
overflow-checks = true   # panics on overflow, as `hrust run`
```

```toml
# .cargo/config.toml: the permissions, baked in at compile time (one flag per line; none = everything denied)
[env]
HRUST_GRANT = "--allow-fs=data\n--allow-env"
HRUST_SCRIPT = "tool.hrs"   # env::args()[0], as in `hrust run` (optional)
```

```sh
hrust check --allow-fs=data --allow-env tool.hrs   # the subset and the permissions (H013), as `hrust run` checks them
cargo build --release                              # -> target/release/tool
```

What holds, and is checked in CI on every program of [tests/programs](tests/programs), [examples](examples), [tests/batteries](tests/batteries) and the permission matrix [tests/modes](tests/modes): `hrust run` and the binary give the same stdout, stderr (panic messages name the `.hrs` files when built with `--remap-path-prefix`) and exit code — [hrust-cli/tests/cargo_std.rs](hrust-cli/tests/cargo_std.rs). What does not: the binary has no fuel and no memory limit (no limit code, no `unsafe`; start it under `sh -c 'ulimit -v 262144; exec ./tool'` on Linux), is not deterministic (threads are OS threads, `HashMap` order is std's), and its permission checks guard against mistakes, not against a malicious author: anything compiled by rustc can call the real std.

### Permissions

Off by default, granted like Deno: `--allow-fs[=PATH]`, `--allow-net[=HOST]`, `--allow-run[=PROG]`, `--allow-env`, `--allow-time`, `--allow-threads`. An embedding host grants the same through its config.

- `hrust run` and `hrust check` type-check with the `--allow-*` flags: a program that uses `fs`, `net`, `env`, `time` or threads without the permission is rejected before it runs (H013).
- At run time the path, host and program are checked on every call — by the VM in `hrust run`; in a cargo build by `hrust-std`, whose `std` is a facade over the real std ([batteries/hrust_std.rs](batteries/hrust_std.rs)): `std::fs`, `std::net`, `std::process`, `env::args`, the clock and `thread::sleep` go through the leaf primitives of [batteries/hrust_rt.rs](batteries/hrust_rt.rs) (package `hrust-std-rt`), which use the VM's own permission code ([src/perms.rs](src/perms.rs)) with the flags of `HRUST_GRANT`.

## Sandbox

- The implementation is `#![forbid(unsafe_code)]`; a bug in a script can only affect that script.
- Programs compile to a register bytecode with typed opcodes (`AddI(i32)`, `LtU(u64)`, …).
- **Fuel**: every basic block charges its instruction count, natives charge per element; `--fuel N` (default 10⁹) stops runaway loops with `error: fuel exhausted (N steps) at file.hrs:line:col`.
- **Memory limit**: allocations are accounted in bytes; `--mem-limit 64M` (default 256M) stops runaway growth with `error: memory limit exceeded`. Call depth is limited too.
- Deterministic: no clock, randomness, environment, files or network. `HashMap` iterates in insertion order (Rust leaves the order unspecified; portable programs must not depend on it).

## Roadmap

Everything below is in scope for v0. A box is ticked in the same PR that does the work, with a link to the commit or test.

### Core (done)

- [x] Lexer, parser, type checker, register-bytecode compiler, VM, CLI `run` / `check` / `repl` — [8bf1a61](https://github.com/deknowny/hrust/commit/8bf1a61)
- [x] Differential tests against `rustc --edition 2021 -O` on Linux and macOS — [tests/diff.rs](https://github.com/deknowny/hrust/blob/main/tests/diff.rs), [fdf8b8d](https://github.com/deknowny/hrust/commit/fdf8b8d)
- [x] Panics with Rust's messages and `line:col` — [tests/programs/panic_*.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs), [1a73cba](https://github.com/deknowny/hrust/commit/1a73cba)
- [x] Match exhaustiveness and refutable `let` checks — [bdfdbdd](https://github.com/deknowny/hrust/commit/bdfdbdd)
- [x] Sandbox limits: fuel, memory, call depth — [tests/limits.rs](https://github.com/deknowny/hrust/blob/main/tests/limits.rs), [fdf8b8d](https://github.com/deknowny/hrust/commit/fdf8b8d)

### Language

- [x] Traits: `impl Trait for T`, default methods, `dyn Trait`, coherence (overlapping impls rejected like rustc's E0119, the orphan rule like E0117/E0210 — [tests/check/orphan_*](https://github.com/deknowny/hrust/tree/main/tests/check), checked against rustc) — [tests/programs/traits.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/traits.hrs), [coherence_ok.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/coherence_ok.hrs), [tests/check/coherence_*](https://github.com/deknowny/hrust/tree/main/tests/check), [dyn_trait.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/dyn_trait.hrs), [iterator_impl.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/iterator_impl.hrs)
- [x] Generics: generic `fn` / `struct` / `enum` / `impl` with trait bounds — [tests/programs/generics.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/generics.hrs), [generic_iter.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/generic_iter.hrs), [inventory_traits.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/inventory_traits.hrs)
- [x] Borrow checker (NLL) at `check` time — [tests/borrowck/](https://github.com/deknowny/hrust/tree/main/tests/borrowck) (95 programs, same verdict, error count and lines as rustc; all errors reported), [docs/borrowck-gaps.md](https://github.com/deknowny/hrust/blob/main/docs/borrowck-gaps.md)
- [x] Modules: `mod`, `use`, `pub`, several files — [tests/programs/modules_inline.hrs](https://github.com/deknowny/hrust/blob/main/tests/programs/modules_inline.hrs), [modules_files/](https://github.com/deknowny/hrust/tree/main/tests/programs/modules_files), [modules_panic/](https://github.com/deknowny/hrust/tree/main/tests/programs/modules_panic)
- [x] `macro_rules!`: rules, fragments, repetitions, recursion, hygiene, modules — [macros_rules](https://github.com/deknowny/hrust/blob/main/tests/programs/macros_rules.hrs), [macros_fragments](https://github.com/deknowny/hrust/blob/main/tests/programs/macros_fragments.hrs), [macros_modules/](https://github.com/deknowny/hrust/tree/main/tests/programs/macros_modules), [macros_panic](https://github.com/deknowny/hrust/blob/main/tests/programs/macros_panic.hrs), [tests/check/macro_*](https://github.com/deknowny/hrust/tree/main/tests/check)
- [x] Lifetimes in signatures (accepted and checked by the borrow checker) — [tests/borrowck/](https://github.com/deknowny/hrust/tree/main/tests/borrowck) (`lifetime_*`, `longest_dangling`, `missing_lifetime`, `wrong_lifetime_return`, `first_lifetime_only_ok`, `static_and_struct_ok`)

### Runtime

- [x] `Rc`, `RefCell`, `Cell`, `Weak` — [rc_basics](https://github.com/deknowny/hrust/blob/main/tests/programs/rc_basics.hrs), [rc_weak_tree](https://github.com/deknowny/hrust/blob/main/tests/programs/rc_weak_tree.hrs), [rc_refcell_list](https://github.com/deknowny/hrust/blob/main/tests/programs/rc_refcell_list.hrs), [refcell_cell](https://github.com/deknowny/hrust/blob/main/tests/programs/refcell_cell.hrs)
- [x] Threads as deterministic fibers: `thread::spawn`, `thread::scope`, `thread::sleep` (virtual clock), `Arc`, `Mutex`, `RwLock`, atomics, `mpsc`, deadlock detection — [threads_join](https://github.com/deknowny/hrust/blob/main/tests/programs/threads_join.hrs), [threads_channels](https://github.com/deknowny/hrust/blob/main/tests/programs/threads_channels.hrs), [threads_sync](https://github.com/deknowny/hrust/blob/main/tests/programs/threads_sync.hrs), [threads_scope](https://github.com/deknowny/hrust/blob/main/tests/programs/threads_scope.hrs), [threads_panic](https://github.com/deknowny/hrust/blob/main/tests/programs/threads_panic.hrs), [deadlock test](https://github.com/deknowny/hrust/blob/main/tests/limits.rs)
- [ ] I/O as capabilities, off by default, enabled by flag or config: `fs`, `env`, `time`, `random`
- [x] Snapshot and resume: `--snapshot-at`, `--snapshot-on-signal`, `--snapshot-on-file`, `hrust resume`; `.hsnap` format in the [spec](https://github.com/deknowny/hrust/blob/main/docs/spec-v0.md#41-snapshots) — [snapshot tests](https://github.com/deknowny/hrust/blob/main/tests/snapshot.rs) (every test program, split at several points, equals the full run)
- [ ] Async on fibers, tokio-style API: `#[tokio::main]`, `spawn`, `sleep`, `mpsc`, `oneshot`, `join!`, `select!`, `timeout`

### Modes

- [x] run: sandbox with fuel, memory limit, determinism — [tests/limits.rs](https://github.com/deknowny/hrust/blob/main/tests/limits.rs)
- [x] speed: the `hrust-std` crates (std facade, `hrust_rt` leaf primitives, the batteries' own `.hrs` sources as crates) — a `.hrs` program compiled unchanged by cargo against them; differential test "`hrust run` == cargo build" (stdout, stderr, exit code) on every program of tests/programs, examples, tests/batteries and the permission matrix tests/modes — [hrust-std/](https://github.com/deknowny/hrust/tree/main/hrust-std), [hrust-cli/tests/cargo_std.rs](https://github.com/deknowny/hrust/blob/main/hrust-cli/tests/cargo_std.rs). `hrust build` (a crate generated by the CLI) was removed: hrust is an interpreter

### Permissions

- [x] `--allow-fs[=PATH]`: `std::fs` limited to PATH (read, write, copy, rename, remove, create_dir, exists) — [io_files](https://github.com/deknowny/hrust/blob/main/tests/programs/io_files.hrs), [path outside → `io::Error` PermissionDenied](https://github.com/deknowny/hrust/blob/main/tests/limits.rs); `use std::fs` without the flag is H013
- [x] `--allow-net[=HOST]`: `std::net::TcpStream` and the `ureq` HTTP client limited to HOST, `http://` and `https://` (TLS is rustls, supplied by the host: hrust-cli in `run`, `hrust-std-rt` in a cargo build — [https_basics](https://github.com/deknowny/hrust/blob/main/tests/modes/https_basics.hrs), run == cargo build against a local server with a self-signed certificate); without it H013, another host is `io::Error` PermissionDenied — [http_basics](https://github.com/deknowny/hrust/blob/main/tests/batteries/http_basics.hrs) (identical to std + ureq against a local server), [permission tests](https://github.com/deknowny/hrust/blob/main/tests/limits.rs)
- [x] `--allow-run[=PROG]`: `std::process::Command` (`output`, `status`, args, env, `current_dir`, `Stdio`) limited to PROG; without it `std::process` (but `process::exit`) is H013, a program outside the list is `io::Error` PermissionDenied — [process_basics](https://github.com/deknowny/hrust/blob/main/tests/batteries/process_basics.hrs) (identical to std), [permission tests](https://github.com/deknowny/hrust/blob/main/tests/limits.rs)
- [x] `--allow-env`: `std::env::var` / `vars` (`env::args` needs no permission) — [env_denied](https://github.com/deknowny/hrust/blob/main/tests/check/env_denied.hrs)
- [x] `--allow-time`: real clock (`Instant`, `SystemTime`); without it both run on the deterministic virtual clock (`SystemTime` starts at `--epoch`, default 0) and move only with `sleep`
- [ ] `--allow-threads`: OS threads; in v0 the flag is an error — threads always run as deterministic fibers in `run`
- [ ] `random`: seeded deterministic generator; real entropy behind a flag
- [x] `--fuel=unlimited`, `--mem-limit` in `run`
- [x] the same permissions from an embedding host (`Engine::permissions`) — [docs/embedding.md](docs/embedding.md)
- [x] Done when: a program touching `fs` without `--allow-fs` is rejected by `run` and `check`, and a path outside the allowed one is an error both in `run` and in a cargo build with hrust-std — [tests/modes/](https://github.com/deknowny/hrust/tree/main/tests/modes) (`h013_*`, `fs_denied`, `net_denied`, `run_denied`, run == cargo build)

### Performance

Median wall time in ms (Linux CI runner, process start included; full tables and method in [docs/perf.md](docs/perf.md)). Targets: **v0** — not slower than CPython on any task, 2× faster than CPython on loops; **then** — within 2× of Lua 5.4 on every task. The order of the work is P1–P7 in [docs/design-review-2026-11-28.md](docs/design-review-2026-11-28.md) §4.

| task | hrust (first) | hrust (now) | CPython | Lua 5.4 | v0 target | v0 done | then | then done |
|---|---:|---:|---:|---:|---:|:-:|---:|:-:|
| hello (start-up floor) | — | 4 | 10 | 1 | — | — | — | — |
| fib(30), calls | 201 | 56 | 60 | 32 | ≤ 60 | [x] | ≤ 64 | [x] |
| loop 10M, `%` + `wrapping_add` | 1251 | 193 | 910 | 119 | ≤ 455 | [x] | ≤ 238 | [x] |
| strings, `format!` | 74 | 23 | 48 | 37 | ≤ 48 | [x] | ≤ 74 | [x] |
| HashMap | 129 | 38 | 59 | 10 | ≤ 59 | [x] | ≤ 20 | [ ] |
| sort | 591 | 73 | 203 | 546 | ≤ 203 | [x] | ≤ 1092 | [x] |
| struct methods | 284 | 29 | 36 | 21 | ≤ 36 | [x] | ≤ 42 | [x] |
| closures, iterators | 403 | 85 | 123 | 24 | ≤ 123 | [x] | ≤ 48 | [ ] |

"now" and the other columns come from one CI run (run 46172505433, PR #32, AMD EPYC 9V45; "first" is from an older runner). The runner's CPU changes between runs and shifts the ratios too (fib is 1.1× CPython on this runner and 0.8–1.2× on others with the same bytecode), so compare only within one run; callgrind instruction counts in [docs/perf.md](docs/perf.md) are the stable signal.

- [x] Benchmarks vs rustc, CPython, Lua, QuickJS, Node.js in CI — [benches/](https://github.com/deknowny/hrust/blob/main/benches), [9a78744](https://github.com/deknowny/hrust/commit/9a78744)
- [x] Fused compare-and-branch, immediate operands, wrapping ops — [e4156ec](https://github.com/deknowny/hrust/commit/e4156ec), [acafd0d](https://github.com/deknowny/hrust/commit/acafd0d)
- [x] Hot dispatch loop owns the value stack; in-place instruction matching — [6b438f9](https://github.com/deknowny/hrust/commit/6b438f9), [0985626](https://github.com/deknowny/hrust/commit/0985626)
- [x] Fuel checked only at function entry and loop headers — [6f8f129](https://github.com/deknowny/hrust/commit/6f8f129)
- [x] Specialized scalar opcodes (P1) and cheaper calls and returns (P2) — [#13](https://github.com/deknowny/hrust/pull/13), [docs/perf.md](docs/perf.md)
- [ ] Unboxed number registers
- [x] Iterator fusion: range + `map`/`filter` with literal closures + `sum`/`count`/`fold`/`for_each` as one loop (P5) — [#20](https://github.com/deknowny/hrust/pull/20)
- [ ] Closures called from natives without re-entering the dispatch loop (non-literal closures, `collect`, `for`)
- [x] `iter_mut` loops without per-element references, fused `HashMap` entry updates, `push` on owned Vecs (P3) — [#22](https://github.com/deknowny/hrust/pull/22), [#27](https://github.com/deknowny/hrust/pull/27), [#30](https://github.com/deknowny/hrust/pull/30)
- [x] `format!` without per-argument strings (P6) — [#24](https://github.com/deknowny/hrust/pull/24)
- [x] Inlining of small `&self`/`&mut self` methods; calls enter the callee directly — [#32](https://github.com/deknowny/hrust/pull/32), [#22](https://github.com/deknowny/hrust/pull/22)
- [ ] `&mut` references in general without allocation (`Value::Ref(Rc<Place>)` remains outside the lowered cases)
- [x] docs/perf.md with profile hot spots — [docs/perf.md](docs/perf.md)

### Tooling

- [x] `repl` — [src/main.rs](https://github.com/deknowny/hrust/blob/main/src/main.rs)
- [x] `check` with rustc-like errors and `line:col` — [tests/check.rs](https://github.com/deknowny/hrust/blob/main/tests/check.rs)
- [ ] `hrust fmt`
- [ ] rust-analyzer support (`hrust ide` generates `rust-project.json`)

### Embedding

- [x] Embedding API: `hrust::engine::Engine` — permissions, fuel / memory / wall-time limits, captured output, one engine for many scripts and runs — [docs/embedding.md](docs/embedding.md), [tests/embedding.rs](https://github.com/deknowny/hrust/blob/main/tests/embedding.rs)
- [x] Host functions: `Engine::register_fn("module::name", params, ret, closure)`, called as `module::name(..)` from any module, type-checked, `Result<T, String>` with the host's error as a value — [tests/embedding.rs](https://github.com/deknowny/hrust/blob/main/tests/embedding.rs)
- [ ] Host functions over structs and maps; `#[hrust::export]` for host types
- [ ] `use module::name;` for host functions (today: full paths)

### Packages and batteries

- [x] `json`: the `serde_json` battery (`Value`, `from_str`, `to_string`, `to_string_pretty`, indexing, `as_*` / `is_*`), written in the hrust subset; output identical to the real serde_json — [batteries/serde_json.hrs](https://github.com/deknowny/hrust/blob/main/batteries/serde_json.hrs), [tests/batteries/](https://github.com/deknowny/hrust/tree/main/tests/batteries), [tests/batteries.rs](https://github.com/deknowny/hrust/blob/main/tests/batteries.rs)
- [x] `regex`: the `regex` battery (`Regex`, `is_match`, `find`, `find_iter`, `captures`, `replace`/`replace_all`, `split`), a Pike VM in the hrust subset: linear time, output identical to the real regex crate — [batteries/regex.hrs](https://github.com/deknowny/hrust/blob/main/batteries/regex.hrs), [tests/batteries/regex_basics.hrs](https://github.com/deknowny/hrust/blob/main/tests/batteries/regex_basics.hrs)
- [x] `time`: `Instant` / `Duration` / `SystemTime` from std (real clock under `--allow-time`, virtual clock without), RFC 3339 and durations through the `humantime` battery — [batteries/humantime.hrs](https://github.com/deknowny/hrust/blob/main/batteries/humantime.hrs), [tests/batteries/time_rfc3339.hrs](https://github.com/deknowny/hrust/blob/main/tests/batteries/time_rfc3339.hrs), [virtual clock test](https://github.com/deknowny/hrust/blob/main/tests/limits.rs)
- [ ] `hash` (sha2, crc)
- [ ] `csv`
- [ ] Packages from git with a hash lock

## Non-goals

- A JIT compiler.
- `unsafe` code, in hrust programs or in the implementation (`#![forbid(unsafe_code)]`).
- Full compatibility with crates.io: hrust ships its own batteries instead.
- A compiler mode: native speed is cargo with `hrust-std`, not an hrust command.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
