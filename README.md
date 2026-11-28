# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**hrust** ("хруст", `.hrs` files) is a subset of Rust that runs instantly in a sandboxed bytecode VM: every valid hrust program is a valid Rust program with the same output.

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
cargo install --git https://github.com/deknowny/hrust
```

No dependencies besides the Rust standard library; the `hrust` binary needs no toolchain at run time.

## Usage

```sh
hrust run FILE.hrs [--fuel N] [--mem-limit SIZE]   # check, compile to bytecode, run
hrust check FILE.hrs                                # type-check only: errors with line:col
hrust repl                                          # interactive session
```

Exit codes: the program's own (0, or 101 on panic like Rust), 1 check error, 102 fuel exhausted, 103 memory limit.

## What v0 supports

- `fn`, `let` (with patterns, `let … else`), `const`, nested `fn`
- `struct` (named, tuple, unit), `enum` with data, `impl` blocks: methods (`self`, `&self`, `&mut self`) and associated functions
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]`, `impl Display`, `impl Default`, `impl From<T>` (used by `?` and `.into()`)
- `match` with guards, or-patterns, ranges, `@` bindings, struct/tuple/slice patterns; `if let`, `while let`, `matches!`
- `loop` (with `break value`), `while`, `for` over ranges, collections and iterators; labels
- closures (`move`, `Fn`/`FnMut`, `impl Fn` arguments and returns, `Box<dyn Fn>`)
- `Option`, `Result`, `?`; `Vec`, `VecDeque`, `HashMap`, `HashSet`, `BTreeMap`, `BTreeSet`, `String`/`&str` with their common methods
- lazy iterator adapters (`map`, `filter`, `zip`, `enumerate`, `rev`, `flat_map`, `peekable`, `scan`, …) and consumers (`collect`, `sum`, `fold`, `min_by_key`, …)
- `println!`, `print!`, `eprintln!`, `format!`, `write!`, `vec!`, `panic!`, `assert!`, `assert_eq!`, `unreachable!`, `todo!` — full format specs (`{:>8.2}`, `{:#?}`, `{:08b}`, `{name}`, …)
- panics with Rust's messages and `file:line:col` (unwrap on `None`, index out of bounds, overflow, division by zero, …)

Not yet: user generics and traits, modules, lifetimes on structs, `Rc`/`RefCell`, threads, async, `macro_rules!`, I/O beyond stdout/stderr.
The full list, and what `check` rejects, is in the [specification](docs/spec-v0.md).

## Sandbox

- The implementation is `#![forbid(unsafe_code)]`; a bug in a script can only affect that script.
- Programs compile to a register bytecode with typed opcodes (`AddI(i32)`, `LtU(u64)`, …).
- **Fuel**: every basic block charges its instruction count, natives charge per element; `--fuel N` (default 10⁹) stops runaway loops with `error: fuel exhausted (N steps) at file.hrs:line:col`.
- **Memory limit**: allocations are accounted in bytes; `--mem-limit 64M` (default 256M) stops runaway growth with `error: memory limit exceeded`. Call depth is limited too.
- Deterministic: no clock, randomness, environment, files or network. `HashMap` iterates in insertion order (Rust leaves the order unspecified; portable programs must not depend on it).

## Status and roadmap

v0 — the language core above, differential-tested against `rustc` on Linux and macOS.

- v0: run / check / repl, sandbox limits, the subset above
- v1: modules, user traits, embedding API for host applications, more of std
- v2: generics, borrow checking at compile time

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
