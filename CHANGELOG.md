# Changelog

hrust follows [semantic versioning](https://semver.org/) from 1.0: the language subset, the CLI flags and the `Engine` API are stable; the snapshot format, the bytecode and the items hidden from the documentation are not.

## 1.0.0 (2026-12-25)

The first stable release aligns the supported APIs and execution behavior with Rust. [Known differences](docs/borrowck-gaps.md).

### Breaking

- **Zero external dependencies by default.** HTTPS requires the `tls` feature on `hrust-cli` or `hrust-std-ureq`. On Linux and macOS that feature adds 15 external crates including build dependencies. On Windows x86_64 it adds 14. The optional `hrust/tokio-timer` feature adds two crates.
- **std is std.** `std::process` has std's API and signatures: `Child` with `stdin` / `stdout` / `stderr` fields, `ChildStdin: write_all`, `ChildStdout: read / read_to_end / read_to_string`, pipelines through `Stdio::from(child.stdout.take().unwrap())`, `id() -> u32`, `wait_with_output(self)`. What std does not have moved to the new `hrust_os` crate, as extension traits: `CommandExt` (`stderr_to_stdout`, `process_group` — was `new_process_group(true)`, `stdin_file`, `stdout_file`, `stderr_file`), `ChildExt` (`wait_timeout(Duration)` — was milliseconds, `signal`, `signal_group`, `peek_exit`, `close`), `ExitStatusExt::signal`, `Signal`, `pending_signal()`, `hrust_os::fs::{FileLock, write_atomic}`. Removed: `Command::stdin_from_stdout`, `Child::read_stdout` / `read_stderr` / `write_stdin` / `close_stdin`.
- **`check` is as strict as rustc where it was not:** a `&mut` used by value twice (`let a = r; let b = r;`), struct update syntax (`S { a, ..base }` moves the rest of `base`), a closure consuming a captured variable, and arithmetic on `&&T` are errors, as in rustc.
- **Unknown `std::fs` functions are errors** (they used to type-check and fail at run time).
- **Permissions, Deno's names.** `--allow-fs[=PATH]` is split into `--allow-read[=PATH]` and `--allow-write[=PATH]`; `--allow-env[=NAME,...]` takes a list; `--allow-threads` is gone. An empty value (`--allow-read=`, as from an unset variable) is an error instead of everything. `--allow-run=NAME` is the file `NAME` in `PATH`: the script's program is resolved and must be that file (`/tmp/git` no longer passes for `git`).
- **No limits by default in the CLI.** `hrust run` runs to completion like `cargo run`; `--fuel N|unlimited` and `--mem-limit SIZE` are replaced by `--max-steps N` and `--max-memory SIZE`. An embedding `Engine` keeps its limits.
- **The contract is `cargo run`:** the differential tests compare with rustc's debug semantics (overflow checks on), not `-O`.
- **Library API.** The public API is `engine`, `perms`, `diag` and the new `syntax` module (tokens, for formatters; replaces `hrust::lexer`). The other modules and free functions are hidden and not covered by SemVer. `Outcome` gains `exit: Exit`; `Permissions` gains a builder (`Permissions::new().allow_read("data")`) and `from_flags`; its `fs` field is replaced by `read` and `write`, `env` is a list. `Engine::compile*` stop after `compile_timeout` (default 10 s, H030).
- The `hrust build` hint and `HRUST_DUMP` are gone.

### Added

- `Engine::run_async` and `Engine::async_fn` for host futures, async `std::thread::sleep`, and `Engine::set_interrupt` for both run modes. The VM supplies a real timer by default. Embeddings can supply their own timer, enable `tokio-timer`, or opt into virtual sleep. [Async embedding](docs/embedding.md#async-host-functions)
- `CpuPool` and `Engine::cpu_pool` limit how many async runs compute at once. Scripts take turns by fuel steps and hold no turn while they wait. [Limiting CPU use](docs/embedding.md#limiting-cpu-use)
- `std::path` (`Path`, `PathBuf`, `StripPrefixError`), `std::ffi` (`OsStr`, `OsString`), `std::fs::File` with `io::Read` / `io::Write` (and `write!` / `writeln!`), `io::BufReader<File>` with `read_line` / `lines`, `fs::read_dir` (`DirEntry`), `fs::metadata` / `symlink_metadata` (`Metadata`, `FileType`); every `std::fs` function takes any `AsRef<Path>`. `File::open`, `read_dir`, `metadata` and `Path::exists` & co. need `--allow-read`, `File::create` `--allow-write`; in a cargo build `hrust-std` checks `File`, `read_dir` and `metadata` too. [Filesystem API](docs/reference.md#6-modes-and-permissions)
- H013 names the access a `std::fs` call needs: a read needs `--allow-read`, a write `--allow-write` (it used to accept either flag for both).
- `hrust FILE.hrs` runs a file; a `#!/usr/bin/env -S hrust run --allow-read` first line makes a script executable.
- Compile errors show the source line with the construct underlined and a `= help:` line, as rustc does; a missing permission says what is missing and which flag grants it.
- Unknown flags suggest the closest one (and the replacement of a removed flag).
- `Engine::compile*` and `Engine::run` turn an internal panic into an H900 error instead of unwinding into the host.
- `SECURITY.md` (the sandbox model and what it does not protect), `CONTRIBUTING.md`, `RELEASING.md`, a release workflow with prebuilt binaries and `install.sh`, an MSRV (1.89) job, a start-up benchmark against `cargo run` and `rust-script`.

### Fixed

- An index out of bounds of a slice or array is reported at the start of the expression, as rustc does; for a `Vec` it stays at the bracket.
- `&mut v[a..b]` is a reference to that part of the vector or array. Changing it (`v[1..3].copy_from_slice(..)`, `.sort()`, `.fill(..)`, `for x in &mut v[1..]`, passing it to a function) used to stop the run with an internal error. Added `split_at_mut`, `split_first_mut`, `split_last_mut`, `chunks_mut`, `chunks_exact_mut`, `copy_within`, `swap_with_slice` and `as_mut_slice`.
- `{:?}` of `std::process::ExitStatus` prints the status in words too, as std does since Rust 1.101: `ExitStatus(unix_wait_status(0, "exit status: 0"))`.
- On Unix, process polling, process signals and CLI signal handling use the system ABI. `rustix` and `signal-hook` are no longer Cargo dependencies.
- Long function bodies and long `else if` chains compiled in quadratic time (20 000 statements: minutes); the borrow checker is now linear in the length of a body.
- Released earlier as 0.1 sandbox fixes (#54): `--allow-fs` could be left through symlinks; a grant through a symlinked prefix (`/tmp` on macOS) did not match; deeply nested programs aborted the host with a stack overflow (now H010 past 512 levels).
