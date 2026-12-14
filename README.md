# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/hrust-cli.svg)](https://crates.io/crates/hrust-cli)
[![docs.rs](https://img.shields.io/docsrs/hrust)](https://docs.rs/hrust)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Rust scripts that start in milliseconds, in a sandbox.** hrust runs a subset of Rust in a bytecode VM: no compile step, and no files, network or processes unless you allow them. A program hrust accepts is a Rust program — `cargo run` prints the same.

[Examples](examples) · [Language reference](docs/reference.md) · [Processes and files](docs/process-io.md) · [Embedding](docs/embedding.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

```console
$ cargo install hrust-cli
$ cat examples/count.hrs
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
$ ./examples/count.hrs examples/fox.txt
   4 the
   3 dog
   3 fox
```

The script asks for exactly one permission. Without it, it does not start:

```console
$ hrust examples/count.hrs examples/fox.txt
error[H013]: `std::fs::read_to_string` needs read access
 --> examples/count.hrs:6:16
  |
6 |     let text = std::fs::read_to_string(&path).unwrap();
  |                ^^^^^^^^^^^^^^^^^^^^^^^
  |
  = help: run with `--allow-read` (`--allow-read=PATH` limits it to PATH)

error: aborting due to 1 previous error
```

## Why hrust

- **Instant.** `hrust run` checks and starts a script in a few milliseconds, straight from source; `cargo run` compiles first, `rust-script` on the first run. [Numbers below](#speed).
- **Sandboxed.** Files, network, processes, environment and the real clock are off until granted, with Deno's flags: `--allow-read[=PATH]`, `--allow-write[=PATH]`, `--allow-net[=HOST]`, `--allow-run[=PROGRAM]`, `--allow-env[=NAME]`, `--allow-time`. Step and memory limits on request.
- **Real Rust.** Rust's syntax, std's names and signatures, rustc's borrow checker verdicts, the same output. When a script outgrows the interpreter, it already is a Rust crate.
- **Embeddable.** One crate without dependencies runs scripts inside your application, with host functions, permissions and limits per engine ([embedding](docs/embedding.md)).

## Install

```sh
cargo install hrust-cli                                                                    # any platform with Rust
curl -fsSL https://github.com/deknowny/hrust/releases/latest/download/install.sh | sh     # Linux, macOS
```

Prebuilt binaries for Linux (x86_64, aarch64), macOS (Apple silicon, Intel) and Windows are on the [releases page](https://github.com/deknowny/hrust/releases). hrust needs no Rust toolchain at run time; building it needs Rust 1.89 or newer.

## Usage

```sh
hrust run [FLAGS] FILE.hrs [ARGS...]   # check and run; also `hrust FILE.hrs`, or a `#!` line
hrust check [FLAGS] FILE.hrs           # every error, as rustc reports them
hrust repl                             # an interactive session
```

| flag | grants |
|---|---|
| `--allow-read[=PATH,...]` | reading files (under PATH) |
| `--allow-write[=PATH,...]` | writing, creating, removing files (under PATH) |
| `--allow-net[=HOST[:PORT],...]` | `std::net` and the `ureq` HTTP client |
| `--allow-run[=PROGRAM,...]` | `std::process::Command` (programs run outside the sandbox) |
| `--allow-env[=NAME,...]` | `std::env::var` / `vars` |
| `--allow-time` | the real clock (otherwise a deterministic virtual one) |
| `-A`, `--allow-all` | everything: no sandbox |
| `--max-steps N`, `--max-memory SIZE` | stop a run past N steps or SIZE bytes |

A program that names a capability it was not granted is rejected before it runs; a path, host or program outside the grant is an ordinary `io::Error` of kind `PermissionDenied`. The rules and their limits: [SECURITY.md](SECURITY.md).

## The contract

Every program `hrust check` accepts compiles with rustc (edition 2021) and prints the same stdout and stderr and exits with the same code as its debug build (`cargo run`), panics included. CI checks this on every program of the test corpus, against rustc and against a cargo build. Where hrust differs, by design:

- `HashMap` and `HashSet` iterate in insertion order (Rust's order is random; don't depend on either).
- Threads run as deterministic fibers.
- hrust is a subset: a program outside it is rejected with an error at the construct, never run differently.

What std lacks for scripts — process groups, signals, a wait with a timeout, lock files, atomic writes — is in the `hrust_os` crate, as extension traits ([processes and files](docs/process-io.md)).

### The subset

- items: `fn` (generic, `where`), `struct`, `enum`, `impl`, `trait` (default methods, supertraits, blanket impls, `dyn Trait`), `const`, `type`, `mod` (inline and files), `use`, `pub`, `macro_rules!`
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]`; `impl Display`, `Debug`, `Default`, `From`, `Iterator`, operator traits
- patterns everywhere (`match` with guards, or-patterns, ranges, `@`, slices; `if let`, `while let`, `let … else`), closures (`move`, `Fn`/`FnMut`, `impl Fn`, `Box<dyn Fn>`), labels, `?`
- the borrow checker (NLL), with rustc's verdict, error count and lines on the corpus ([known differences](docs/borrowck-gaps.md))
- std: `Option`, `Result`, `String`, `Vec`, `VecDeque`, `HashMap`, `HashSet`, `BTreeMap`, `BTreeSet`, iterators and their adapters, `Rc`, `Weak`, `RefCell`, `Cell`, threads (`spawn`, `scope`, `Arc`, `Mutex`, `RwLock`, atomics, `mpsc`), `Duration`, `Instant`, `SystemTime`, `std::fs` (`read`, `read_to_string`, `write`, `create_dir*`, `remove*`, `rename`, `copy`, `exists`, `read_dir`, `metadata`, `File`), `std::io::{Read, Write, BufRead, BufReader}`, `std::path` (`Path`, `PathBuf`), `std::ffi` (`OsStr`, `OsString`), `std::process` (`Command`, `Child`, pipes), `std::net::TcpStream`, `std::env`, `std::io::stdin`; formatting macros with full format specs
- crates, written in the subset under the real crates' names and with their output: `serde_json`, `regex`, `humantime`, `ureq`

Not yet: `OpenOptions`, `BufWriter`, `Drop` impls, async, `i128`. The full list, and what `check` rejects, is in the [language reference](docs/reference.md).

## Speed

From the command to the output of a small script, median of 5 runs on a Linux CI runner ([benches/startup.py](benches/startup.py), run by CI on every change; "first time" is a fresh build with the crates already downloaded):

| | std only ([script](benches/startup_script.hrs)) | with `regex` ([script](benches/startup_regex.hrs)) |
|---|---:|---:|
| `hrust run` | **5 ms** | **37 ms** |
| `cargo run`, first time | 159 ms | 2 798 ms |
| `cargo run`, again | 13 ms | 19 ms |
| `rust-script`, first time | 217 ms | 5 851 ms |
| `rust-script`, again (cached binary) | 2 ms | 3 ms |
| `python3`, the same program | 9 ms | — |

hrust wins whenever a script is new or just edited: there is nothing to compile and no crate to build. A cached `rust-script` binary starts faster, and as an interpreter hrust is much slower than a compiled binary on long computations. Steady-state numbers against CPython and Lua are in [docs/perf.md](docs/perf.md). When a script needs native speed, compile the same file with cargo against [`hrust-std`](hrust-std), which keeps its permissions ([how](docs/reference.md#6-modes-and-permissions)).

## Embedding

```rust
use hrust::engine::{Engine, HostType, HostValue};
use hrust::perms::Permissions;

let mut engine = Engine::new(); // everything denied; 10⁹ steps, 256 MiB, 10 s to compile
engine
    .permissions(Permissions::new().allow_read("data"))
    .register_fn("app::user", &[HostType::Int], HostType::Str, |args| match args[0] {
        HostValue::Int(id) => Ok(HostValue::Str(format!("user {id}"))),
        _ => unreachable!("the checker guarantees the types"),
    });
let script = engine.compile(r#"fn main() { println!("{}", app::user(7).unwrap()); }"#, "main.hrs")?;
let out = engine.run(&script, &[]);
assert_eq!(out.stdout, b"user 7\n");
```

A script never crashes the host: limits, panics and internal errors end the run with an outcome. More in [docs/embedding.md](docs/embedding.md).

## License

MIT or Apache-2.0, at your option.
