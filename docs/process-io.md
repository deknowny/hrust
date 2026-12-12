# Processes and files in hrust

Use `--allow-run[=PROGRAM]` to spawn a command. `spawn` returns immediately and
inherits the host's standard streams by default. Choose `Stdio::piped()` for
a stream the script will transfer or capture. In an embedding, explicitly pipe
streams you want to collect in the script. The synchronous `output` and
`status` APIs retain their existing defaults.

```rust
use std::process::{Command, Stdio};

fn main() -> Result<(), std::io::Error> {
    let mut producer = Command::new("printf");
    producer.arg("hello").stdout(Stdio::piped());
    let mut source = producer.spawn()?;

    let mut consumer = Command::new("wc");
    consumer.arg("-c").stdout(Stdio::piped());
    consumer.stdin_from_stdout(&source);
    let mut sink = consumer.spawn()?;

    let output = sink.wait_with_output()?;
    let status = source.wait()?;
    assert!(status.success() && output.status.success());
    println!("{}", String::from_utf8_lossy(&output.stdout));
    sink.close()?;
    source.close()?;
    Ok(())
}
```

- A pipeline transfers the upstream stdout pipe to the downstream stdin.
  Collect and check both exit statuses.
- `read_stdout` and `read_stderr` read one chunk of at most 1 MiB. For a
  nonzero request, an empty chunk indicates EOF. `write_stdin` reports the
  number of bytes accepted. Call `close_stdin` to send EOF.
- Streaming reads and writes block. Use a direct pipe for substantial
  transfers between commands. Use `wait_with_output` to drain both output
  streams concurrently, or explicitly read them before `wait`.
- `stdin_file`, `stdout_file` and `stderr_file` connect a file descriptor
  directly. Paths are relative to the script's current directory and require
  an independent `--allow-fs[=PATH]` grant. stdout and stderr share one file
  offset when both are redirected to the same path.
- `try_wait` polls without closing stdin. `wait` and `wait_timeout` close
  it. The timeout uses real milliseconds and reports `None` if it expires.
- On Unix, `new_process_group(true)` opens a private group before execution.
  Send `Signal::Hangup`, `Interrupt`, `Terminate` or `Kill` with `signal` or
  `signal_group`. On Linux and macOS, `peek_exit` checks whether the group
  leader exited while reserving its PID. Signal descendants before reaping
  the leader with `wait` or `try_wait`. `ExitStatus::signal` reports the
  terminating Unix signal when there is no exit code.
- Close child handles after use. Closing an unreaped child kills and reaps it
  and, if it owns a private group, first kills the group. The VM also disposes
  of outstanding children when a run ends. Snapshots wait until open child
  and lock handles have been released.

The standalone CLI and compiled std facade enable Unix process support.
Embedders can enable the core crate's `unix-process` feature when they need
private groups and Unix signals.

For standalone tasks that need to clean up on shutdown, run the CLI with
`--handle-signals` and poll `std::process::pending_signal()` at intervals
while supervising children. On a nonzero result, stop and wait for managed
groups, release other resources, and return the desired exit code. This is
cooperative. The flag does not interrupt a blocking read or wait. Embedders
can supply an analogous signal flag on the engine.

## File locks and publication

Open `std::fs::FileLock` with `--allow-fs[=PATH]` and use `try_lock` or
`try_lock_shared`. A conflicting lock returns `false`. Release the lock
with `unlock` or `close`. Keep the lock file at the same path so processes
continue to contend on the same inode. Linux and macOS use advisory flock
semantics.

`std::fs::write_atomic(path, bytes)` stages content in the destination
directory, syncs it, replaces the name and syncs the directory on Unix. A
failed pre-publication operation cleans up the staging file and preserves the
previous destination. A directory-sync error can occur after publication.
On Unix, new files start with mode 0600 subject to umask; replacing a regular
file preserves its permission bits. A final symlink is replaced as a directory
entry, subject to the filesystem grant.
