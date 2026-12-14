# Processes and files

Scripts run programs with `std::process`, exactly as in Rust, under
`--allow-run[=PROGRAM,...]`. What std does not offer — process groups,
signals, a wait with a timeout, files as standard streams, lock files, atomic
writes — is in the `hrust_os` battery, as extension traits on std's types.
A program that uses it is still Rust: compiled by cargo, it depends on the
`hrust-os` crate.

## std: spawn, pipes, pipelines

```rust
use std::io::Write;
use std::process::{Command, Stdio};

fn main() -> std::io::Result<()> {
    // printf hello | wc -c
    let mut producer = Command::new("printf").arg("hello").stdout(Stdio::piped()).spawn()?;
    let consumer = Command::new("wc")
        .arg("-c")
        .stdin(Stdio::from(producer.stdout.take().unwrap()))
        .stdout(Stdio::piped())
        .spawn()?;
    let output = consumer.wait_with_output()?;
    assert!(producer.wait()?.success() && output.status.success());
    println!("{}", String::from_utf8_lossy(&output.stdout).trim());

    // write to a child's stdin, then collect its output
    let mut cat = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    cat.stdin.take().unwrap().write_all(b"ABCD")?;
    let output = cat.wait_with_output()?;
    assert_eq!(output.stdout, b"ABCD");
    Ok(())
}
```

- `spawn` returns at once; the child inherits the script's streams unless
  they are set. `output` and `status` wait.
- `read` returns one chunk (up to the buffer's length); `0` is end of stream.
  `read_to_end` / `read_to_string` read to the end.
- hrust has no `Drop`: dropping a `ChildStdin` does not close it. `wait` and
  `wait_with_output` close it before waiting, as std does, so writing then
  `wait_with_output` works; reading a child's stdout to the end *before*
  waiting, while its stdin is still open, blocks (in Rust the dropped
  `ChildStdin` would have closed it). Children still open when the run ends
  are killed and reaped.

## hrust_os: groups, signals, timeouts, files

```rust
use hrust_os::process::{ChildExt, CommandExt, Signal};
use std::process::Command;
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let mut server = Command::new("./server").process_group().stderr_to_stdout().spawn()?;
    if server.wait_timeout(Duration::from_secs(30))?.is_none() {
        server.signal_group(Signal::Terminate)?;
        server.wait()?;
    }
    server.close()
}
```

- `CommandExt::process_group` starts the child in a group of its own (Unix);
  `ChildExt::signal_group` signals the whole group. Signal descendants before
  reaping the leader; `peek_exit` (Linux, macOS) tells whether the leader
  exited without reaping it.
- `wait_timeout` closes stdin and waits up to the duration (real time).
- `stdin_file`, `stdout_file`, `stderr_file` connect a file directly
  (`--allow-read` for stdin, `--allow-write` for the others). stdout and
  stderr share one offset when both go to the same path.
- `close` releases the child's pipes; a running child is killed and reaped,
  with its group if it has one.
- `ExitStatusExt::signal` is the signal that ended the child.

### Shutting down on a signal

Run the script with `hrust run --handle-signals` and poll
`hrust_os::process::pending_signal()` while supervising children: on a
nonzero result, stop the children, release resources and exit. This is
cooperative: a blocking read or wait is not interrupted. Embedders supply the
same flag with `Engine::signal_flag`.

### Lock files and atomic writes

`hrust_os::fs::FileLock::open(path)` (needs `--allow-write`) with
`try_lock` / `try_lock_shared` (`false` when someone else holds it),
`unlock`, `close`. Everyone who competes must use the same path; Linux and
macOS use advisory `flock`.

`hrust_os::fs::write_atomic(path, bytes)` writes a staging file in the same
directory, syncs it, renames it over `path` and syncs the directory: readers
see the old or the new contents, never a part. On a failure before the
rename the old file stays. New files start with mode 0600 (subject to the
umask); replacing a file keeps its permission bits.
