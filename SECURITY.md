# Security

## Reporting a vulnerability

Report it privately through GitHub's [security advisories](https://github.com/deknowny/hrust/security/advisories/new). Please do not open a public issue. You will get an answer within a week.

## What the sandbox protects

`hrust run` and an embedding `Engine` execute scripts in a safe-Rust interpreter. On Unix, small private FFI modules handle OS process operations and CLI signal handlers. Script access to files, programs, the network, the environment and the real clock goes through permission checks.

| the program uses | needs | checked |
|---|---|---|
| `std::fs` reads (`read`, `read_to_string`, `exists`, `metadata`, `read_dir`, `File::open`, `copy` source; `Path::exists` & co.) | `--allow-read[=PATH,...]` | every call, the path resolved through symlinks |
| `std::fs` writes (`write`, `create_dir*`, `remove*`, `rename`, `File::create`, `copy` target) | `--allow-write[=PATH,...]` | every call, the path resolved through symlinks |
| `std::net`, `ureq` | `--allow-net[=HOST[:PORT],...]` | every connection |
| `std::process::Command` | `--allow-run[=PROGRAM,...]` | every spawn |
| `std::env::var`, `vars` | `--allow-env[=NAME,...]` | every read |
| the real clock | `--allow-time` | (otherwise a virtual clock) |

Without a permission, a program that names the capability is rejected before it runs (error H013); a path, host or program outside the grant is an ordinary `io::Error` of kind `PermissionDenied`.

Resources are bounded on request (`--max-steps`, `--max-memory`; in an embedding `Engine::fuel`, `memory`, `timeout`). The compiler rejects programs nested deeper than 512 levels instead of overflowing the host's stack. Script panics, execution limits and handled internal errors end the run with an exit code.

## What it does not protect

- **`--allow-run=NAME` means the file `NAME` is in the host's `PATH`.** The script's program is resolved the same way (a path to its real file) and must be that file; hrust starts the resolved path, so `/tmp/git` or a `PATH` the script sets for the child cannot stand in for `git`.
- **Granted programs run outside the sandbox.** `--allow-run=git` lets the script run `git` with any arguments, and `git` can do anything you can. Grant `--allow-run` only to programs you would let the script's author run.
- **`--allow-all` (`-A`) turns the sandbox off.**
- **The path check and the file operation are separate system calls.** Another process that replaces a directory with a symlink between the two can redirect the operation. Do not grant write access to a directory an attacker can also write to.
- **The CLI has no compile-time limit.** An embedding `Engine` defaults to a 10-second compilation budget (`Engine::compile_timeout`). Limit the size of untrusted source inputs.
- **Synchronous blocking calls run until they return.** The wall-time limit stops VM execution at checkpoints. In `run_async` the limit also stops waits on async functions and sleep timers.
- **Snapshots are trusted input.** `hrust resume` restores a `.hsnap` written by hrust; it checks the format, version and program hash, but a crafted file is not a supported attack surface. Resume only snapshots you wrote.
- **Native builds are not sandboxed.** A `.hrs` program compiled with cargo against `hrust-std` checks the same permissions, but that only guards against mistakes: anything compiled by rustc can call the real std.

For hostile code, run hrust in its own process with OS limits (a container, `ulimit`, seccomp) in addition to its own checks.
