# hrust-std

The std facade (`hrust-std`), its leaf primitives (`rt`, package `hrust-std-rt`) and the batteries (`serde_json`, `regex`, `humantime`, `ureq`, `hrust_os`) as Rust crates, for compiling a `.hrs` program with cargo (README of the repository, "Speed").

The `src/` files are **generated** copies of `batteries/` and `src/perms.rs`, so that every crate is self-contained for crates.io. Edit the originals, then run `python3 scripts/sync-std.py`; CI fails on a stale copy.
