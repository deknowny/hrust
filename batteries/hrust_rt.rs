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

// ------------------------------------------------------------------ TCP

use std::collections::HashMap;
use std::io::Read;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn sockets() -> &'static Mutex<(u64, HashMap<u64, TcpStream>)> {
    static S: OnceLock<Mutex<(u64, HashMap<u64, TcpStream>)>> = OnceLock::new();
    S.get_or_init(|| Mutex::new((1, HashMap::new())))
}

fn closed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")
}

fn with<T>(h: u64, f: impl FnOnce(&mut TcpStream) -> std::io::Result<T>) -> std::io::Result<T> {
    let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
    match g.1.get_mut(&h) {
        Some(s) => f(s),
        None => Err(closed()),
    }
}

/// Connect (timeout in ms, 0 = none); a handle for the other `tcp_*` calls.
pub fn tcp_connect(host: String, port: u16, ms: u64) -> std::io::Result<u64> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "could not resolve to any address");
    for addr in (host.as_str(), port).to_socket_addrs()? {
        let c = if ms > 0 { TcpStream::connect_timeout(&addr, Duration::from_millis(ms)) } else { TcpStream::connect(addr) };
        match c {
            Ok(s) => {
                let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
                let id = g.0;
                g.0 += 1;
                g.1.insert(id, s);
                return Ok(id);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub fn tcp_write(h: u64, data: Vec<u8>) -> std::io::Result<usize> {
    with(h, |s| s.write_all(&data).map(|_| data.len()))
}

pub fn tcp_read(h: u64, max: usize) -> std::io::Result<Vec<u8>> {
    with(h, |s| {
        let mut buf = vec![0u8; max.min(1 << 20)];
        let n = s.read(&mut buf)?;
        buf.truncate(n);
        Ok(buf)
    })
}

pub fn tcp_shutdown(h: u64, how: u8) -> std::io::Result<()> {
    let how = match how {
        0 => Shutdown::Read,
        1 => Shutdown::Write,
        _ => Shutdown::Both,
    };
    with(h, |s| s.shutdown(how))
}

pub fn tcp_timeout(h: u64, ms: u64) -> std::io::Result<()> {
    let t = if ms == 0 { None } else { Some(Duration::from_millis(ms)) };
    with(h, |s| s.set_read_timeout(t).and_then(|_| s.set_write_timeout(t)))
}

pub fn tcp_close(h: u64) {
    let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
    g.1.remove(&h);
}

pub fn tcp_peer(h: u64) -> std::io::Result<String> {
    with(h, |s| s.peer_addr().map(|p| p.to_string()))
}

/// An `io::Error` of the named kind (`InvalidData`, `InvalidInput`, ...).
pub fn io_error(kind: String, msg: String) -> std::io::Error {
    use std::io::ErrorKind as K;
    let k = match kind.as_str() {
        "NotFound" => K::NotFound,
        "PermissionDenied" => K::PermissionDenied,
        "ConnectionRefused" => K::ConnectionRefused,
        "ConnectionReset" => K::ConnectionReset,
        "NotConnected" => K::NotConnected,
        "InvalidInput" => K::InvalidInput,
        "InvalidData" => K::InvalidData,
        "TimedOut" => K::TimedOut,
        "UnexpectedEof" => K::UnexpectedEof,
        "Unsupported" => K::Unsupported,
        _ => K::Other,
    };
    std::io::Error::new(k, msg)
}
