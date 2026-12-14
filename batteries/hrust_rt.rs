//! Leaf primitives of the batteries on std (package `hrust-std-rt`, crate
//! `hrust_rt`): the same signatures as the VM natives behind `hrust_rt::*`
//! (`src/natives.rs`, `rt.*`). `tests/batteries.rs` compiles every battery
//! against this crate; a program compiled by cargo with hrust-std links it in
//! place of the VM natives, together with the std facade (`hrust_std.rs`) that
//! routes `std::fs`, `std::env`, `std::time`, `std::thread::sleep`,
//! `std::process` and `std::net` through it.
//!
//! Permissions are the VM's own code (`src/perms.rs`), granted at compile time:
//! `HRUST_GRANT` holds the `--allow-*` flags, one per line (unset: everything
//! denied), and `HRUST_SCRIPT` the script path (`env::args()[0]`, as in
//! `hrust run`); set them in the program's `.cargo/config.toml` (`[env]`).

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "../src/perms.rs"]
#[allow(dead_code)]
mod perms;

/// The permissions this binary was built with (no flags: everything denied).
fn grant() -> &'static perms::Permissions {
    static G: OnceLock<perms::Permissions> = OnceLock::new();
    G.get_or_init(|| {
        let mut p = perms::Permissions::default();
        for flag in option_env!("HRUST_GRANT").unwrap_or("").lines().filter(|l| !l.is_empty()) {
            let _ = p.parse_flag(flag);
        }
        p
    })
}

fn denied(msg: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg)
}

/// Check a path the program reads against `--allow-read` (as the VM does on
/// every `std::fs` call): the normalized path, or `PermissionDenied`.
pub fn check_read(path: &str) -> std::io::Result<std::path::PathBuf> {
    grant().check_path(path, perms::Access::Read).map_err(denied)
}

/// Check a path the program writes, creates or removes against `--allow-write`.
pub fn check_write(path: &str) -> std::io::Result<std::path::PathBuf> {
    grant().check_path(path, perms::Access::Write).map_err(denied)
}

/// `--allow-env[=NAME,..]`: whether the program may read the variable.
pub fn env_allowed(name: &str) -> bool {
    grant().check_env(name)
}

/// `std::env::args()`: the script path, then the arguments after it.
pub fn args() -> Vec<String> {
    let mut v = vec![option_env!("HRUST_SCRIPT").unwrap_or("main").to_string()];
    v.extend(std::env::args().skip(1));
    v
}

/// `--allow-time`: the real clock. Without it `Instant` and `SystemTime` run on
/// the virtual clock, which only `thread::sleep` moves.
pub fn time_real() -> bool {
    grant().time
}

/// `--epoch` (seconds since 1970): where the virtual `SystemTime` starts.
pub fn epoch() -> u64 {
    grant().epoch
}

static CLOCK: AtomicU64 = AtomicU64::new(0);

/// Nanoseconds slept on the virtual clock so far.
pub fn clock() -> u64 {
    CLOCK.load(Ordering::SeqCst)
}

/// `thread::sleep` on the virtual clock: the clock moves to the wake-up time,
/// nothing waits (as fibers in the VM).
pub fn sleep_virtual(nanos: u64) {
    let now = CLOCK.load(Ordering::SeqCst);
    CLOCK.fetch_max(now.saturating_add(nanos), Ordering::SeqCst);
    std::thread::yield_now();
}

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
    let program = grant().check_run(&program).map_err(denied)?;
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

#[path = "hrust_process_ops.rs"]
mod process_ops;

fn processes() -> &'static Mutex<process_ops::Processes> {
    static TABLE: OnceLock<Mutex<process_ops::Processes>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(process_ops::Processes::default()))
}

pub fn close_processes() {
    *processes().lock().unwrap_or_else(|e| e.into_inner()) = process_ops::Processes::default();
}

#[allow(clippy::too_many_arguments)]
pub fn process_spawn(
    program: String, args: Vec<String>, envs: Vec<(String, String)>, removed: Vec<String>,
    clear: bool, dir: String, modes: (u8, u8, u8), group: bool, input: u64,
    paths: (String, String, String),
    merge_stderr: bool,
) -> std::io::Result<u64> {
    let program = grant().check_run(&program).map_err(denied)?;
    let checked = |path: String, check: fn(&str) -> std::io::Result<std::path::PathBuf>| {
        if path.is_empty() { Ok(None) } else { check(&path).map(Some) }
    };
    // stdin reads its file, stdout and stderr write theirs
    let files = [checked(paths.0, check_read)?, checked(paths.1, check_write)?, checked(paths.2, check_write)?];
    let launch = process_ops::Launch { program, args, envs, removed, clear, dir, modes, group, input, files, merge_stderr };
    processes().lock().unwrap_or_else(|e| e.into_inner()).spawn(launch)
}

fn child_op<T>(token: u64, operation: impl FnOnce(&mut process_ops::Process) -> std::io::Result<T>) -> std::io::Result<T> {
    let child = processes().lock().unwrap_or_else(|e| e.into_inner()).get(token)?;
    let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
    operation(&mut child)
}

pub fn process_pending_signal() -> i32 {
    // A compiled program has no VM or cooperating host.
    0
}

pub fn process_id(token: u64) -> std::io::Result<u32> {
    child_op(token, process_ops::Process::id)
}

pub fn process_read(token: u64, stderr: bool, max: usize) -> std::io::Result<Vec<u8>> {
    child_op(token, |child| child.read(stderr, max))
}

pub fn process_write(token: u64, data: Vec<u8>) -> std::io::Result<usize> {
    child_op(token, |child| child.write(&data))
}

pub fn process_peek_exit(token: u64) -> std::io::Result<bool> {
    child_op(token, process_ops::Process::peek_exit)
}

pub fn process_close_input(token: u64) -> std::io::Result<()> {
    child_op(token, process_ops::Process::close_input)
}

pub fn process_close(token: u64) -> std::io::Result<()> {
    processes().lock().unwrap_or_else(|e| e.into_inner()).close(token)
}

pub fn process_wait(token: u64, mode: u8, millis: u64) -> std::io::Result<Option<process_ops::Status>> {
    child_op(token, |child| match mode {
        0 => child.try_wait(),
        1 => child.wait_timeout(None),
        _ => child.wait_timeout(Some(Duration::from_millis(millis))),
    })
}

pub fn process_capture(token: u64) -> std::io::Result<process_ops::Captured> {
    child_op(token, process_ops::Process::collect)
}

pub fn process_signal(token: u64, signal: u8, group: bool) -> std::io::Result<()> {
    child_op(token, |child| child.signal(signal, group))
}

#[path = "hrust_fs_ops.rs"]
mod fs_ops;

fn locks() -> &'static Mutex<fs_ops::Locks> {
    static TABLE: OnceLock<Mutex<fs_ops::Locks>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(fs_ops::Locks::default()))
}

pub fn lock_open(path: String) -> std::io::Result<u64> {
    let path = check_write(&path)?;
    locks().lock().unwrap_or_else(|e| e.into_inner()).open(&path)
}

pub fn lock_try(token: u64, exclusive: bool) -> std::io::Result<bool> {
    let table = locks().lock().unwrap_or_else(|e| e.into_inner());
    fs_ops::try_lock(table.get(token)?, exclusive)
}

pub fn lock_unlock(token: u64) -> std::io::Result<()> {
    let table = locks().lock().unwrap_or_else(|e| e.into_inner());
    fs_ops::unlock(table.get(token)?)
}

pub fn lock_close(token: u64) -> std::io::Result<()> {
    locks().lock().unwrap_or_else(|e| e.into_inner()).close(token)
}

pub fn write_atomic(path: String, data: Vec<u8>) -> std::io::Result<()> {
    fs_ops::write_atomic(&check_write(&path)?, &data)
}

// ------------------------------------------------------------------ TCP and TLS

use std::collections::HashMap;
use std::io::Read;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[cfg(feature = "tls")]
#[path = "hrust_tls.rs"]
mod hrust_tls;

/// A connection of the socket table: TCP, or TLS over TCP.
trait Conn: Read + Write + Send {
    fn tcp(&self) -> &TcpStream;
    fn close(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Conn for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

#[cfg(feature = "tls")]
impl Conn for hrust_tls::Stream {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
    fn close(&mut self) -> std::io::Result<()> {
        hrust_tls::close(self)
    }
}

type Table = (u64, HashMap<u64, Box<dyn Conn>>);

fn sockets() -> &'static Mutex<Table> {
    static S: OnceLock<Mutex<Table>> = OnceLock::new();
    S.get_or_init(|| Mutex::new((1, HashMap::new())))
}

fn closed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")
}

fn with<T>(h: u64, f: impl FnOnce(&mut Box<dyn Conn>) -> std::io::Result<T>) -> std::io::Result<T> {
    let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
    match g.1.get_mut(&h) {
        Some(s) => f(s),
        None => Err(closed()),
    }
}

fn add(c: Box<dyn Conn>) -> u64 {
    let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
    let id = g.0;
    g.0 += 1;
    g.1.insert(id, c);
    id
}

fn connect(host: &str, port: u16, ms: u64) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "could not resolve to any address");
    for addr in (host, port).to_socket_addrs()? {
        let c = if ms > 0 { TcpStream::connect_timeout(&addr, Duration::from_millis(ms)) } else { TcpStream::connect(addr) };
        match c {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Connect (timeout in ms, 0 = none); a handle for the other `tcp_*` calls.
pub fn tcp_connect(host: String, port: u16, ms: u64) -> std::io::Result<u64> {
    grant().check_host(&host, port).map_err(denied)?;
    Ok(add(Box::new(connect(&host, port, ms)?)))
}

/// Connect and run the TLS client handshake (`hrust_tls.rs`); a handle for the
/// other `tcp_*` calls, which then read and write plaintext.
pub fn tls_connect(host: String, port: u16, ms: u64) -> std::io::Result<u64> {
    grant().check_host(&host, port).map_err(denied)?;
    #[cfg(feature = "tls")]
    {
        let tcp = connect(&host, port, ms)?;
        let name = host.trim_start_matches('[').trim_end_matches(']');
        Ok(add(Box::new(hrust_tls::connect(name, tcp)?)))
    }
    #[cfg(not(feature = "tls"))]
    {
        let _ = ms;
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "hrust: no TLS in this build (hrust-cli without the `tls` feature)"))
    }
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
    with(h, |s| {
        if how != Shutdown::Read {
            let _ = s.close();
        }
        s.tcp().shutdown(how)
    })
}

pub fn tcp_timeout(h: u64, ms: u64) -> std::io::Result<()> {
    let t = if ms == 0 { None } else { Some(Duration::from_millis(ms)) };
    with(h, |s| s.tcp().set_read_timeout(t).and_then(|_| s.tcp().set_write_timeout(t)))
}

pub fn tcp_close(h: u64) {
    let mut g = sockets().lock().unwrap_or_else(|e| e.into_inner());
    g.1.remove(&h);
}

pub fn tcp_peer(h: u64) -> std::io::Result<String> {
    with(h, |s| s.tcp().peer_addr().map(|p| p.to_string()))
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
        "WriteZero" => K::WriteZero,
        "Unsupported" => K::Unsupported,
        _ => K::Other,
    };
    std::io::Error::new(k, msg)
}
