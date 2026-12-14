# Contributing

- `cargo test` runs everything that needs no network; the differential tests (`tests/diff.rs`, `tests/borrowck.rs`, `tests/check.rs`, `tests/batteries.rs`, `hrust-cli/tests/cargo_std.rs`) also need `rustc` and `cargo` on PATH and compare hrust with them.
- A change in what hrust accepts comes with a program in `tests/programs` (it must print what rustc's build prints) or in `tests/check` / `tests/borrowck` (with rustc's verdict in the header).
- `cargo fmt -p hrust -p hrust-cli` and `cargo clippy -p hrust -p hrust-cli --all-targets -- -D warnings` must be clean.
- CI checks that the core crate builds without dependencies with default features disabled. The default `tokio-timer` feature powers sleeps in `Engine::run_async`.
- Breaking changes to the language subset, the CLI flags or the `Engine` API wait for a major version; say so in CHANGELOG.md under "Breaking".
- `batteries/` and `src/perms.rs` are copied into the crates under `hrust-std/` (and `hrust-cli/src/hrust_tls.rs`): after editing them run `python3 scripts/sync-std.py`; CI checks the copies.
