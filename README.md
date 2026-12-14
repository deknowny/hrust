# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Run Rust scripts in milliseconds, with permissions you set.** hrust checks and runs a subset of Rust in a bytecode VM, straight from source. Use familiar `std` APIs and grant file, network, process and environment access as needed.

## Try it

Build the current 1.0 development version with Rust 1.89 or newer.

```sh
git clone https://github.com/deknowny/hrust.git
cd hrust
cargo install --locked --path hrust-cli
```

Run the word-count example with read access to a single file. [Script source](examples/count.hrs)

```console
$ hrust run --allow-read=examples/fox.txt examples/count.hrs examples/fox.txt
   4 the
   3 dog
   3 fox
```

Without the flag, `hrust check` and `hrust run` point to the call and show the permission it needs.

```console
$ hrust run examples/count.hrs examples/fox.txt
error[H013]: `std::fs::read_to_string` needs read access
 --> examples/count.hrs:6:16
  |
6 |     let text = std::fs::read_to_string(&path).unwrap();
  |                ^^^^^^^^^^^^^^^^^^^^^^^
  |
  = help: run with `--allow-read` (`--allow-read=PATH` limits it to PATH)

error: aborting due to 1 previous error
```

[Examples](examples) · [Language reference](docs/reference.md) · [Processes and files](docs/process-io.md) · [Embedding](docs/embedding.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

## Install

The source build above works on Linux, macOS and Windows. The 1.0 release workflow targets Linux x86_64 and aarch64, macOS Apple silicon and Intel, and Windows x86_64. The release page is where the prebuilt archives and `install.sh` will appear. A prebuilt `hrust` runs without a Rust toolchain. [Releases](https://github.com/deknowny/hrust/releases)

## Usage

```sh
hrust run [FLAGS] FILE.hrs [ARGS...]   # check and run, also `hrust FILE.hrs`, or a `#!` line
hrust check [FLAGS] FILE.hrs           # check the script without running it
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

Using a capability without its flag produces H013. A path, host or program outside a grant can return an `io::Error` with kind `PermissionDenied`. Child processes run with the host's permissions. For how path grants and limits work, see the security model. [SECURITY.md](SECURITY.md)

## Rust compatibility

CI compares stdout, exit status, and panic messages and source locations against rustc's debug semantics. It also compares compiler verdicts on the borrow-checker corpus and runs the programs built with cargo against `hrust-std`. [Differential tests](tests/diff.rs) · [Borrow-checker tests](tests/borrowck.rs) · [Native build tests](hrust-cli/tests/cargo_std.rs)

`HashMap` and `HashSet` iterate in insertion order, and threads run as deterministic fibers. Known compatibility gaps include trait methods accepted without `use` and the absence of `Drop` implementations. [Known differences](docs/borrowck-gaps.md#outside-the-borrow-checker-known-differences)

What std lacks for scripts — process groups, signals, a wait with a timeout, lock files, atomic writes — is in the `hrust_os` crate, as extension traits ([processes and files](docs/process-io.md)).

The subset covers generics, traits, closures, modules, `macro_rules!`, common collections, iterators and filesystem APIs including `Path`, `PathBuf`, `File` and `read_dir`. The bundled `serde_json`, `regex`, `humantime` and `ureq` crates implement subsets of their Rust counterparts. [Language reference](docs/reference.md)

## Speed

Time from command to output, in milliseconds. Each result is the median of five runs on a Linux x86_64 GitHub Actions runner. First runs start from a fresh build with dependencies downloaded. [Benchmark script](benches/startup.py) · [CI results](https://github.com/deknowny/hrust/actions/runs/49302356080)

| | std only ([script](benches/startup_script.hrs)) | with `regex` ([script](benches/startup_regex.hrs)) |
|---|---:|---:|
| `hrust run` | **6 ms** | **54 ms** |
| `cargo run`, first time | 225 ms | 4 081 ms |
| `cargo run`, again | 18 ms | 25 ms |
| `rust-script`, first time | 303 ms | 8 738 ms |
| `rust-script`, again (cached binary) | 3 ms | 4 ms |
| `python3`, the same program | 13 ms | — |

A cached `rust-script` binary starts faster in this benchmark. Native builds also run long computations faster. Compile a script with cargo against `hrust-std` to keep its permission checks in a native build. [Native build instructions](docs/reference.md#6-modes-and-permissions) · [Steady-state benchmarks](docs/perf.md)

## Embedding

An `Engine` runs scripts with its own permissions, limits and host functions.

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

The `Engine` returns outcomes for script panics and execution limits. [Embedding guide](docs/embedding.md)

### Embedding with an async host

Register async Rust functions with `async_fn` and call them from ordinary script code. `run_async` returns a `Send` future. In this example the host function and the script's `thread::sleep` both await Tokio timers. Use Tokio with `macros`, `rt` and `time` enabled.

```rust
use hrust::engine::{Engine, HostType, HostValue};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut engine = Engine::new();
    engine.async_fn("host::message", &[], HostType::Str, |_| async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Ok(HostValue::Str("ready".into()))
    });
    let script = engine.compile(r#"
        fn main() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            println!("{}", host::message().unwrap());
        }
    "#, "hello.hrs").unwrap();

    let out = engine.run_async(&script, &[]).await;
    assert_eq!(out.stdout, b"ready\n");
}
```

[Custom timers, virtual time and cancellation](docs/embedding.md#async-host-functions)

**Not yet** · `async` and `.await` inside `.hrs` scripts. [Known differences](docs/borrowck-gaps.md)

## License

MIT or Apache-2.0, at your option.
