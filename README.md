# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/hrust-cli.svg)](https://crates.io/crates/hrust-cli)
[![docs.rs](https://img.shields.io/docsrs/hrust)](https://docs.rs/hrust)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Rust scripts that start in milliseconds, in a sandbox.** hrust runs a subset of Rust in a bytecode VM: no compile step, no files, network or processes unless you allow them. A program hrust accepts is a Rust program: `cargo run` prints the same.

[Examples](examples) · [Language reference](docs/reference.md) · [Processes and files](docs/process-io.md) · [Embedding](docs/embedding.md) · [Changelog](CHANGELOG.md)

```console
$ cargo install hrust-cli
$ cat count.hrs
#!/usr/bin/env -S hrust run --allow-read
use std::collections::HashMap;

fn main() {
    let path = std::env::args().nth(1).expect("usage: count.hrs FILE");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }
    let mut top: Vec<_> = counts.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    for (word, n) in top.iter().take(3) {
        println!("{n:>4} {word}");
    }
}
$ ./count.hrs README.md
  41 the
  23 a
  19 hrust
```

Without the permission the script does not start:

```console
$ hrust run count.hrs README.md
error[H013]: `std::fs` needs file access
 --> count.hrs:6:16
  |
6 |     let text = std::fs::read_to_string(&path).unwrap();
  |                ^^^^^^^ reading files
  |
  = help: run again with `--allow-read` (or `--allow-read=README.md` for this file only)
```

## Why

- **Instant.** `hrust run` starts in ~4 ms and runs straight from source. `cargo run` on a fresh script takes seconds, `rust-script` compiles on first run. ([numbers](#speed))
- **Sandboxed.** Files, network, processes, environment and the real clock are off until granted, Deno-style: `--allow-read[=PATH]`, `--allow-write[=PATH]`, `--allow-net[=HOST]`, `--allow-run[=PROG]`, `--allow-env[=VAR]`, `--allow-time`. Limits on steps and memory on request.
- **Real Rust.** Same syntax, same std names, same output, the borrow checker included. When a script outgrows the interpreter, it is already a Rust crate.
- **Embeddable.** One dependency-free crate runs scripts inside your application with host functions, permissions and limits ([docs/embedding.md](docs/embedding.md)).

## Install

```sh
cargo install hrust-cli                                   # from source, any platform
curl -fsSL https://github.com/deknowny/hrust/releases/latest/download/install.sh | sh
brew install deknowny/tap/hrust                           # macOS, Linux
```

Prebuilt binaries for Linux (x86_64, aarch64), macOS (Apple silicon, Intel) and Windows are on the [releases page](https://github.com/deknowny/hrust/releases).

## Usage

```sh
hrust run [FLAGS] FILE.hrs [ARGS...]   # check and run (also: `hrust FILE.hrs`, or a shebang)
hrust check [FLAGS] FILE.hrs           # every error, as rustc reports it
hrust repl                             # interactive session
```

## The contract

Every program `hrust check` accepts compiles with `rustc` (edition 2021) and prints the same stdout, stderr and exit code as its debug build (`cargo run`), panics included. CI checks this on every program in the test corpus. Where hrust differs, it says so:

- `HashMap` iterates in insertion order (Rust's order is random; don't depend on either).
- Threads are deterministic fibers.
- hrust is a subset: programs outside it are rejected with an error pointing at the construct, never run differently.

What the subset covers is in the [language reference](docs/reference.md).

## Speed

TODO-measure: table hello / a 200-line ops script / fib, columns hrust · cargo run (cold) · cargo run (warm) · rust-script (first, cached) · python3, with hardware and a link to `benches/run.py`.

## Security

The sandbox model, what it does not protect, and how to report a vulnerability: [SECURITY.md](SECURITY.md).

## License

MIT or Apache-2.0, at your option.
