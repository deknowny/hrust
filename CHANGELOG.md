# Changelog

All notable changes. hrust follows [semantic versioning](https://semver.org/) from 1.0: the language subset, the CLI flags and the `Engine` API are stable; the snapshot format, the bytecode and items hidden from the documentation are not.

## 1.0.0 (unreleased)

The first stable release. It breaks compatibility with the 0.1 development versions once, to make "a program hrust accepts is a Rust program with the same output" hold without exceptions.

### Breaking

- **Permissions, Deno's names.** `--allow-fs[=PATH]` is split into `--allow-read[=PATH]` and `--allow-write[=PATH]`; `--allow-env[=NAME,...]` takes a list. `--allow-threads` is gone. An empty value (`--allow-read=`, as from an unset variable) is an error instead of granting everything.
- **No limits by default in the CLI.** `hrust run` runs to completion like `cargo run`; `--fuel N|unlimited` and `--mem-limit SIZE` are replaced by `--max-steps N` and `--max-memory SIZE`. An embedding `Engine` keeps its default limits.
- **Library API.** The public API is `engine`, `perms`, `diag` and the new `syntax` module (tokens, for formatters: replaces `hrust::lexer`). The other modules and free functions are hidden and not covered by SemVer. `Outcome` gains `exit: Exit`; `Permissions` gains a builder (`Permissions::new().allow_read("data")`) and `from_flags`; its `fs` field is replaced by `read` and `write`, `env` is a list.
- `hrust build` hint and `HRUST_DUMP` removed.

### Added

- `hrust FILE.hrs` runs a file; a `#!/usr/bin/env -S hrust run --allow-read` line makes a script executable.
- Compile errors show the source line with a caret under the error, as rustc does.
- Unknown flags suggest the closest one (and the replacement of a removed flag).
- `Engine::compile*` and `Engine::run` turn an internal panic into an H900 error instead of unwinding into the host.
- [SECURITY.md](SECURITY.md): the sandbox model and what it does not protect.

### Fixed (also released as 0.1.x security fixes)

- `--allow-fs` could be left through symlinks: `create_dir_all` through a link created directories outside the root, and writing through a dangling link created its target anywhere.
- A grant through a symlinked prefix (`/tmp`, `/var` on macOS) did not match the paths a program used.
- Deeply nested programs overflowed the host's stack and aborted the process; programs nested deeper than 512 levels are now rejected with H010.
