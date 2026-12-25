# hrust

[![CI](https://github.com/deknowny/hrust/actions/workflows/ci.yml/badge.svg)](https://github.com/deknowny/hrust/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Run Rust scripts in milliseconds, with permissions you set.** hrust checks and runs a subset of Rust in a bytecode VM, straight from source. Use familiar `std` APIs and grant file, network, process and environment access as needed. **Zero dependencies by default. HTTPS is an opt-in feature.**

## Try it

Install with Rust 1.89 or newer, or take a [prebuilt binary](#install). The examples are in the repository.

```sh
cargo install --locked hrust-cli
git clone https://github.com/deknowny/hrust.git
cd hrust
```

Run the word-count example with read access to a single file. [Script source](examples/count.hrs)

```console
$ hrust run --allow-read=examples/fox.txt examples/count.hrs examples/fox.txt
   4 the
   3 dog
   3 fox
```

Without the flag, hrust reports H013 and shows which permission the call needs.

<details>
<summary>See the diagnostic</summary>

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

</details>

[Examples](examples) · [Language reference](docs/reference.md) · [Processes and files](docs/process-io.md) · [Embedding](docs/embedding.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md)

## Install

A prebuilt `hrust` runs without a Rust toolchain. On Linux and macOS, x86_64 and aarch64:

```sh
curl -fsSL https://github.com/deknowny/hrust/releases/latest/download/install.sh | sh
```

With Homebrew:

```sh
brew install deknowny/tap/hrust
```

The archive for Windows x86_64 is on the release page. `cargo install --locked hrust-cli` works on all three systems. [Releases](https://github.com/deknowny/hrust/releases) · [crates.io](https://crates.io/crates/hrust-cli)

For HTTPS in `ureq`, build the CLI with `cargo install --locked hrust-cli --features tls`. The `tls` feature adds 15 external crates on Linux and macOS and 14 on Windows x86_64, including build dependencies. For a native script build, enable `tls` on `hrust-std-ureq`.

## Usage

```sh
hrust run [FLAGS] FILE.hrs [ARGS...]
hrust check [FLAGS] FILE.hrs
hrust repl
```

- `--allow-read` and `--allow-write` grant file access. Add `=PATH` to limit either to a file or directory.
- `--allow-net=HOST`, `--allow-run=PROGRAM` and `--allow-env=NAME` grant network, process and environment access.
- `--allow-time` grants access to the real clock. `--allow-all` grants every capability.
- `--max-steps N` and `--max-memory SIZE` set limits on execution.

Using a capability without its flag produces H013. A path, host or program outside a grant can return an `io::Error` with kind `PermissionDenied`. Child processes run with the host's permissions. For how path grants and limits work, see the security model. [SECURITY.md](SECURITY.md)

## Rust compatibility

CI compares stdout, exit status, and panic messages and source locations against rustc's debug semantics. It also compares compiler verdicts on the borrow-checker corpus and runs the programs built with cargo against `hrust-std`. [Differential tests](tests/diff.rs) · [Borrow-checker tests](tests/borrowck.rs) · [Native build tests](hrust-cli/tests/cargo_std.rs)

`HashMap` and `HashSet` iterate in insertion order, and threads run as deterministic fibers. Known compatibility gaps include trait methods accepted without `use` and the absence of `Drop` implementations. [Known differences](docs/borrowck-gaps.md#outside-the-borrow-checker-known-differences)

`hrust_os` adds process groups, signals, timed waits, file locks and atomic writes. [Processes and files](docs/process-io.md)

The subset covers generics, traits, closures, modules, `macro_rules!`, common collections, iterators and filesystem APIs including `Path`, `PathBuf`, `File` and `read_dir`. The bundled `serde_json`, `regex`, `humantime` and `ureq` crates implement subsets of their Rust counterparts. [Language reference](docs/reference.md)

## Speed

Time from command to output, in milliseconds. Each result is the median of five runs on a Linux x86_64 GitHub Actions runner. First runs start from a fresh build with dependencies downloaded. [Benchmark script](benches/startup.py) · [CI results](https://github.com/deknowny/hrust/actions/runs/49320696038)

| | std only ([script](benches/startup_script.hrs)) | with `regex` ([script](benches/startup_regex.hrs)) |
|---|---:|---:|
| `hrust run` | **4 ms** | **40 ms** |
| `cargo run`, first time | 151 ms | 2 741 ms |
| `cargo run`, again | 12 ms | 16 ms |
| `rust-script`, first time | 220 ms | 6 380 ms |
| `rust-script`, again (cached binary) | 2 ms | 3 ms |
| `python3`, the same program | 9 ms | — |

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

Register async Rust functions with `async_fn` and call them from ordinary script code. `run_async` returns a `Send` future. In this example the host function awaits Tokio and the script's `thread::sleep` uses the VM timer. Enable `macros`, `rt` and `time` on the host's Tokio dependency. The optional `tokio-timer` feature adds two external crates to `hrust` and uses Tokio for script sleeps when a Tokio runtime is active.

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
