//! Leaf primitives of the batteries for native builds: the same signatures as
//! the VM natives behind `hrust_rt::*` (`src/natives.rs`, `rt.*`), on std.
//! `tests/batteries.rs` compiles every battery against this crate; a native
//! `build` links it in place of the VM natives.

use std::io::Write;
use std::process::{Command, Stdio};

/// Run a program to completion. Modes (stdin, stdout, stderr): 1 inherit,
/// 2 piped, 3 null. Returns (raw wait status, exit code or `i32::MIN`, stdout, stderr).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn process_run(
    program: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    removed: Vec<String>,
    clear: bool,
    dir: String,
    stdin: Vec<u8>,
    modes: (u8, u8, u8),
) -> Result<(i32, i32, Vec<u8>, Vec<u8>), std::io::Error> {
    let mut cmd = Command::new(&program);
    cmd.args(&args);
    if clear {
        cmd.env_clear();
    }
    for k in &removed {
        cmd.env_remove(k);
    }
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    if !dir.is_empty() {
        cmd.current_dir(&dir);
    }
    let io = |m: u8| match m {
        1 => Stdio::inherit(),
        2 => Stdio::piped(),
        _ => Stdio::null(),
    };
    cmd.stdin(io(modes.0)).stdout(io(modes.1)).stderr(io(modes.2));
    let mut child = cmd.spawn()?;
    if let Some(mut w) = child.stdin.take() {
        let _ = w.write_all(&stdin);
    }
    let out = child.wait_with_output()?;
    #[cfg(unix)]
    let raw = std::os::unix::process::ExitStatusExt::into_raw(out.status);
    #[cfg(not(unix))]
    let raw = out.status.code().unwrap_or(1) << 8;
    Ok((raw, out.status.code().unwrap_or(i32::MIN), out.stdout, out.stderr))
}
