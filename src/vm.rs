//! The register VM: frames over one value stack, typed opcodes, fuel, memory limit.

use std::io::Write;
use std::rc::Rc;

use crate::bytecode::*;
use crate::diag::Pos;
use crate::iter::IterObj;
use crate::types::{FloatTy, IntTy};
use crate::value::*;

pub const MAX_FRAMES: usize = 20_000;
pub const MAX_SLOTS: usize = 4_000_000;
pub const MAX_NATIVE_DEPTH: usize = 400;
/// Fuel steps between the periodic checks of a run (memory, wall time,
/// snapshot flag and file)
pub const FUEL_TICK: u64 = 4096;

#[derive(Clone, Debug, PartialEq)]
pub enum TrapKind {
    Panic(String),
    Fuel,
    Memory,
    StackOverflow,
    Internal(String),
    /// the current fiber must wait (channel empty, thread not finished, sleep);
    /// the blocking instruction is re-executed when the fiber is resumed
    Block,
    Deadlock,
    /// `std::process::exit(code)`
    Exit(i32),
    /// a snapshot was requested and the VM stopped at a safe point (the
    /// checkpoint instruction is re-executed on resume)
    Snapshot,
    /// the wall-time limit ([`Limits::timeout`]) was exceeded
    Timeout,
    Interrupted,
}

#[derive(Clone, Debug)]
pub struct Trap {
    pub kind: TrapKind,
    pub pos: Option<Pos>,
}

impl Trap {
    pub fn panic(msg: impl Into<String>) -> Trap {
        Trap { kind: TrapKind::Panic(msg.into()), pos: None }
    }
    pub fn internal(msg: impl Into<String>) -> Trap {
        Trap { kind: TrapKind::Internal(msg.into()), pos: None }
    }
}

pub type VResult<T> = Result<T, Trap>;

#[derive(Clone, Copy, Debug)]
pub struct Args {
    pub base: usize,
    pub n: usize,
}

pub type NativeFn = fn(&mut Vm, Args, u32) -> VResult<Value>;

pub enum Sink {
    Stdout(std::io::BufWriter<std::io::Stdout>),
    Capture(Vec<u8>),
}

#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pub(crate) func: u32,
    pub(crate) pc: u32,
    pub(crate) base: u32,
    pub(crate) ret: u32,
    pub(crate) extra: Extra,
}

/// What a frame must do when it returns.
#[derive(Clone, Debug)]
pub(crate) enum Extra {
    None,
    /// write the closure's captures back from its registers
    WriteBack(Rc<Closure>),
    /// borrow-by-swap (`CallSwap`): register 0 holds the receiver taken out
    /// of this place; put it back
    SwapPlace(Rc<Place>),
    /// ... taken out of this absolute stack slot of the same fiber
    SwapSlot(u32),
}

pub(crate) const NATIVE_RET: u32 = u32::MAX;

pub struct Vm<'p> {
    pub prog: &'p Program,
    consts: Vec<Value>,
    pub(crate) async_calls: Option<std::sync::Arc<crate::async_host::Bridge>>,
    /// this run's claim on a [`crate::engine::CpuPool`]
    pub(crate) turn: Option<crate::cpu::Turn>,
    pub stack: Vec<Value>,
    pub(crate) frames: Vec<Frame>,
    pub fuel: u64,
    pub out: Sink,
    pub err_out: Vec<u8>,
    pub capture_err: bool,
    native_ret: Value,
    pub native_depth: usize,
    pub(crate) mem_tick: u32,
    /// threads run as fibers; the running fiber's frames and stack live in
    /// `frames`/`stack`, the others' in their slot here
    pub fibers: Vec<Fiber>,
    pub current: u32,
    /// deterministic virtual clock (ns)
    pub clock: u64,
    /// bumped by every scheduling-relevant state change (progress detection)
    pub events: u64,
    pub perms: crate::perms::Permissions,
    pub started: std::time::Instant,
    /// a snapshot is due once `fuel < snap_fuel` (0 = never)
    pub(crate) snap_fuel: u64,
    /// see `set_fuel_slow`
    pub(crate) fuel_slow: u64,
    snap_trigger: SnapshotTrigger,
    snap_polls: u32,
    /// ordering descriptors by (type id, part): see `crate::ord`
    pub(crate) ord_cache: std::collections::HashMap<(u32, u8), crate::ord::Ord_>,
    /// open connections of `hrust_rt::tcp_*` / `tls_connect` (not part of snapshots)
    pub(crate) sockets: std::collections::HashMap<u64, Sock>,
    pub(crate) processes: crate::process_ops::Processes,
    pub(crate) locks: crate::fs_ops::Locks,
    /// open files of `std::fs::File` (not part of snapshots)
    pub(crate) files: std::collections::HashMap<u64, crate::natives::fsio::OpenFile>,
    pub(crate) next_file: u64,
    /// capabilities the embedding host supplies (TLS)
    pub(crate) host: Host,
    pub(crate) next_socket: u64,
    /// `&local`: one shared place per stack slot (a place is only its slot and
    /// fiber), so taking a reference does not allocate
    local_refs: Vec<Option<Rc<Place>>>,
    /// when the wall-time limit runs out
    pub(crate) deadline: Option<std::time::Instant>,
}

/// When to stop the program and take a snapshot. The VM stops at the first
/// safe point after the request: a loop header or function entry of the main
/// thread, outside callbacks, with no thread waiting inside a host call.
#[derive(Clone, Debug, Default)]
pub struct SnapshotTrigger {
    /// after this many fuel steps
    pub at: Option<u64>,
    /// when this flag becomes true (Ctrl-C handler, embedding host)
    pub flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// when a process-wide signal handler reports a nonzero signal number
    pub signal_atomic: Option<&'static std::sync::atomic::AtomicUsize>,
    /// when this file appears
    pub file: Option<std::path::PathBuf>,
}

impl SnapshotTrigger {
    pub fn is_set(&self) -> bool {
        self.at.is_some() || self.has_external_trigger()
    }

    fn has_external_trigger(&self) -> bool {
        self.flag.is_some() || self.signal_atomic.is_some() || self.file.is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FiberState {
    Ready,
    Done(Value),
    Panicked,
    Joined,
}

#[derive(Debug)]
pub struct Fiber {
    pub(crate) frames: Vec<Frame>,
    pub stack: Vec<Value>,
    pub native_depth: usize,
    pub state: FiberState,
    pub wake_at: u64,
    pub sleeping: bool,
    /// `thread::scope` this fiber belongs to (joined at scope end)
    pub scope: Option<u32>,
    /// running somewhere up the host call stack: must not be resumed
    pub active: bool,
    /// the thread's closure (its captures are released when the thread ends)
    pub(crate) closure: Option<Rc<Closure>>,
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub fuel: u64,
    pub mem: u64,
    pub perms: crate::perms::Permissions,
    pub snapshot: SnapshotTrigger,
    pub host: Host,
    /// wall-time limit of a run, checked at loop headers and function entries
    pub timeout: Option<std::time::Duration>,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            fuel: 1_000_000_000,
            mem: 256 << 20,
            perms: crate::perms::Permissions::default(),
            snapshot: SnapshotTrigger::default(),
            host: Host::default(),
            timeout: None,
        }
    }
}

/// Filesystem base and baseline child environment selected by an embedding.
#[derive(Clone)]
pub struct ProcessContext {
    pub(crate) directory: std::path::PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

/// What the embedding host supplies to the VM beyond std. The core has no
/// dependencies, so it has no TLS of its own: `hrust_rt::tls_connect` (the
/// `https://` of the `ureq` battery) uses `tls`, and without it fails with an
/// `io::Error` of kind `Unsupported`. `hrust-cli` plugs in rustls (feature `tls`).
/// `fns` are the host functions of [`crate::engine::Engine::register_fn`].
#[derive(Clone, Default)]
pub struct Host {
    pub tls: Option<std::sync::Arc<dyn TlsConnector>>,
    pub fns: Vec<crate::engine::HostFn>,
    pub process_context: Option<ProcessContext>,
    pub signal_flag: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    pub signal_atomic: Option<&'static std::sync::atomic::AtomicUsize>,
    pub interrupt: Option<std::sync::Arc<dyn Fn() -> crate::engine::Interrupt + Send + Sync>>,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Host").field("tls", &self.tls.is_some()).field("fns", &self.fns).finish()
    }
}

/// A TLS client supplied by the host ([`Host::tls`]).
pub trait TlsConnector: Send + Sync {
    /// Run the client handshake for `host` (the name the certificate must be
    /// valid for) over a connected `tcp`; certificate checks are the connector's.
    fn connect(&self, host: &str, tcp: std::net::TcpStream) -> std::io::Result<Box<dyn TlsStream>>;
}

/// An established TLS connection: plaintext reads and writes.
pub trait TlsStream: std::io::Read + std::io::Write + Send {
    /// The underlying TCP connection (timeouts, shutdown, peer address).
    fn tcp(&self) -> &std::net::TcpStream;
    /// Send the TLS close notification.
    fn close(&mut self) -> std::io::Result<()>;
}

/// A connection of the socket table.
pub(crate) enum Sock {
    Tcp(std::net::TcpStream),
    Tls(Box<dyn TlsStream>),
}

impl Sock {
    pub(crate) fn tcp(&self) -> &std::net::TcpStream {
        match self {
            Sock::Tcp(s) => s,
            Sock::Tls(t) => t.tcp(),
        }
    }

    pub(crate) fn shutdown(&mut self, how: std::net::Shutdown) -> std::io::Result<()> {
        if let Sock::Tls(t) = self {
            if how != std::net::Shutdown::Read {
                let _ = t.close();
            }
        }
        self.tcp().shutdown(how)
    }
}

impl std::io::Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Sock::Tcp(s) => s.read(buf),
            Sock::Tls(t) => t.read(buf),
        }
    }
}

impl std::io::Write for Sock {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Sock::Tcp(s) => s.write(buf),
            Sock::Tls(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Sock::Tcp(s) => s.flush(),
            Sock::Tls(t) => t.flush(),
        }
    }
}

// ------------------------------------------------------------------ integer helpers

#[inline]
pub fn widen(t: IntTy, x: i64) -> i128 {
    if matches!(t, IntTy::U64 | IntTy::Usize) {
        x as u64 as i128
    } else {
        x as i128
    }
}

#[inline]
pub fn narrow(t: IntTy, v: i128) -> Option<i64> {
    if v < t.min() || v > t.max() {
        None
    } else {
        Some(v as i64)
    }
}

/// Truncate to the type's width and canonicalise (sign- or zero-extend).
#[inline]
pub fn wrap(t: IntTy, v: i128) -> i64 {
    let bits = t.bits();
    if bits == 64 {
        return v as i64;
    }
    let m = (v as u128) & ((1u128 << bits) - 1);
    if t.signed() && (m >> (bits - 1)) & 1 == 1 {
        (m as i128 - (1i128 << bits)) as i64
    } else {
        m as i64
    }
}

#[inline]
pub fn int_bin(op: IntOp, t: IntTy, a: i64, b: i64) -> VResult<i64> {
    macro_rules! typed {
        ($ty:ty) => {{
            let (x, y) = (a as $ty, b as $ty);
            match op {
                IntOp::Add => x.checked_add(y).map(|v| v as i64).ok_or_else(|| Trap::panic("attempt to add with overflow")),
                IntOp::Sub => x.checked_sub(y).map(|v| v as i64).ok_or_else(|| Trap::panic("attempt to subtract with overflow")),
                IntOp::Mul => x.checked_mul(y).map(|v| v as i64).ok_or_else(|| Trap::panic("attempt to multiply with overflow")),
                IntOp::Div => {
                    if y == 0 {
                        return Err(Trap::panic("attempt to divide by zero"));
                    }
                    x.checked_div(y).map(|v| v as i64).ok_or_else(|| Trap::panic("attempt to divide with overflow"))
                }
                IntOp::Rem => {
                    if y == 0 {
                        return Err(Trap::panic("attempt to calculate the remainder with a divisor of zero"));
                    }
                    x.checked_rem(y).map(|v| v as i64).ok_or_else(|| Trap::panic("attempt to calculate the remainder with overflow"))
                }
                IntOp::And => Ok((x & y) as i64),
                IntOp::Or => Ok((x | y) as i64),
                IntOp::Xor => Ok((x ^ y) as i64),
                IntOp::Shl | IntOp::Shr => {
                    if b < 0 || b >= t.bits() as i64 {
                        return Err(Trap::panic(if op == IntOp::Shl {
                            "attempt to shift left with overflow"
                        } else {
                            "attempt to shift right with overflow"
                        }));
                    }
                    if op == IntOp::Shl {
                        Ok(x.wrapping_shl(b as u32) as i64)
                    } else {
                        Ok(x.wrapping_shr(b as u32) as i64)
                    }
                }
            }
        }};
    }
    match t {
        IntTy::I8 => typed!(i8),
        IntTy::I16 => typed!(i16),
        IntTy::I32 => typed!(i32),
        IntTy::I64 | IntTy::Isize => typed!(i64),
        IntTy::U8 => typed!(u8),
        IntTy::U16 => typed!(u16),
        IntTy::U32 => typed!(u32),
        IntTy::U64 | IntTy::Usize => typed!(u64),
    }
}

#[inline]
pub fn int_wrap(op: IntOp, t: IntTy, a: i64, b: i64) -> i64 {
    macro_rules! typed {
        ($ty:ty) => {{
            let (x, y) = (a as $ty, b as $ty);
            (match op {
                IntOp::Sub => x.wrapping_sub(y),
                IntOp::Mul => x.wrapping_mul(y),
                _ => x.wrapping_add(y),
            }) as i64
        }};
    }
    match t {
        IntTy::I8 => typed!(i8),
        IntTy::I16 => typed!(i16),
        IntTy::I32 => typed!(i32),
        IntTy::I64 | IntTy::Isize => typed!(i64),
        IntTy::U8 => typed!(u8),
        IntTy::U16 => typed!(u16),
        IntTy::U32 => typed!(u32),
        IntTy::U64 | IntTy::Usize => typed!(u64),
    }
}

/// Inline fast path for the most common integer operations; None means
/// "take the general path" (other ops/types, or overflow → panic there).
#[inline(always)]
fn int_fast(op: IntOp, t: IntTy, a: i64, b: i64) -> Option<i64> {
    match t {
        IntTy::I64 | IntTy::Isize => match op {
            IntOp::Add => a.checked_add(b),
            IntOp::Sub => a.checked_sub(b),
            IntOp::Mul => a.checked_mul(b),
            _ => None,
        },
        IntTy::U64 | IntTy::Usize => {
            let (x, y) = (a as u64, b as u64);
            match op {
                IntOp::Add => x.checked_add(y).map(|v| v as i64),
                IntOp::Sub => x.checked_sub(y).map(|v| v as i64),
                IntOp::Mul => x.checked_mul(y).map(|v| v as i64),
                IntOp::Rem if y != 0 => Some((x % y) as i64),
                _ => None,
            }
        }
        IntTy::I32 => {
            let (x, y) = (a as i32, b as i32);
            match op {
                IntOp::Add => x.checked_add(y).map(|v| v as i64),
                IntOp::Sub => x.checked_sub(y).map(|v| v as i64),
                IntOp::Mul => x.checked_mul(y).map(|v| v as i64),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Compare canonical integer representations of type `t`.
#[inline(always)]
fn cmp_int(t: IntTy, x: i64, y: i64) -> std::cmp::Ordering {
    if matches!(t, IntTy::U64 | IntTy::Usize) {
        (x as u64).cmp(&(y as u64))
    } else {
        x.cmp(&y)
    }
}

#[inline]
fn cmp_holds(op: CmpOp, o: std::cmp::Ordering) -> bool {
    use std::cmp::Ordering::*;
    match op {
        CmpOp::Eq => o == Equal,
        CmpOp::Ne => o != Equal,
        CmpOp::Lt => o == Less,
        CmpOp::Le => o != Greater,
        CmpOp::Gt => o == Greater,
        CmpOp::Ge => o != Less,
    }
}

pub fn round_f(t: FloatTy, v: f64) -> f64 {
    if t == FloatTy::F32 {
        v as f32 as f64
    } else {
        v
    }
}

pub fn float_to_int(t: IntTy, f: f64) -> i64 {
    match t {
        IntTy::I8 => f as i8 as i64,
        IntTy::I16 => f as i16 as i64,
        IntTy::I32 => f as i32 as i64,
        IntTy::I64 | IntTy::Isize => f as i64,
        IntTy::U8 => f as u8 as i64,
        IntTy::U16 => f as u16 as i64,
        IntTy::U32 => f as u32 as i64,
        IntTy::U64 | IntTy::Usize => f as u64 as i64,
    }
}

pub fn type_err(what: &str, v: &Value) -> Trap {
    Trap::internal(format!("expected {}, found {}", what, v.kind()))
}

impl<'p> Vm<'p> {
    pub fn new(prog: &'p Program, limits: &Limits, out: Sink) -> Vm<'p> {
        use crate::bytecode::Constant;
        let consts = prog
            .consts
            .iter()
            .map(|constant| match constant {
                Constant::Bool(value) => Value::Bool(*value),
                Constant::Float(value) => Value::Float(*value),
                Constant::Char(value) => Value::Char(*value),
                Constant::Str(value) => Value::str(value.clone()),
            })
            .collect();
        mem_reset(limits.mem);
        let mut vm = Vm {
            prog,
            consts,
            async_calls: None,
            turn: None,
            stack: Vec::new(),
            frames: Vec::new(),
            fuel: limits.fuel,
            out,
            err_out: Vec::new(),
            capture_err: false,
            native_ret: Value::Unit,
            native_depth: 0,
            mem_tick: 0,
            fibers: vec![Fiber {
                frames: vec![],
                stack: vec![],
                native_depth: 0,
                state: FiberState::Ready,
                wake_at: 0,
                sleeping: false,
                scope: None,
                active: true,
                closure: None,
            }],
            current: 0,
            clock: 0,
            events: 0,
            perms: limits.perms.clone(),
            started: std::time::Instant::now(),
            snap_fuel: match limits.snapshot.at {
                Some(n) => limits.fuel.saturating_sub(n).saturating_add(1),
                None => 0,
            },
            fuel_slow: 0,
            snap_trigger: limits.snapshot.clone(),
            snap_polls: 0,
            ord_cache: std::collections::HashMap::new(),
            sockets: std::collections::HashMap::new(),
            processes: crate::process_ops::Processes::default(),
            locks: crate::fs_ops::Locks::default(),
            files: std::collections::HashMap::new(),
            next_file: 1,
            host: limits.host.clone(),
            next_socket: 1,
            local_refs: Vec::new(),
            deadline: limits.timeout.and_then(|d| std::time::Instant::now().checked_add(d)),
        };
        vm.set_fuel_slow();
        vm
    }

    /// The place of stack slot `root` of the running fiber (shared, see `local_refs`).
    #[inline]
    fn local_ref(&mut self, root: usize) -> Rc<Place> {
        let cur = self.current;
        if let Some(Some(p)) = self.local_refs.get(root) {
            if p.fiber == cur {
                return p.clone();
            }
        }
        let p = Rc::new(Place::stack(root, cur));
        if self.local_refs.len() <= root {
            self.local_refs.resize(root + 1, None);
        }
        self.local_refs[root] = Some(p.clone());
        p
    }

    pub fn write_out(&mut self, s: &str, err: bool) {
        if err {
            if self.capture_err {
                self.err_out.extend_from_slice(s.as_bytes());
            } else {
                let _ = std::io::stderr().write_all(s.as_bytes());
            }
            return;
        }
        match &mut self.out {
            Sink::Stdout(w) => {
                let _ = w.write_all(s.as_bytes());
            }
            Sink::Capture(v) => v.extend_from_slice(s.as_bytes()),
        }
    }

    pub fn flush(&mut self) {
        if let Sink::Stdout(w) = &mut self.out {
            let _ = w.flush();
        }
    }

    pub fn charge(&mut self, n: u64) -> VResult<()> {
        match self.fuel.checked_sub(n) {
            Some(f) => {
                self.fuel = f;
                Ok(())
            }
            None => {
                self.fuel = 0;
                Err(Trap { kind: TrapKind::Fuel, pos: None })
            }
        }
    }

    // ------------------------------------------------------------------ places

    #[inline]
    fn stk(&self, fiber: u32) -> &Vec<Value> {
        if fiber == self.current {
            &self.stack
        } else {
            &self.fibers[fiber as usize].stack
        }
    }

    #[inline]
    fn stk_mut(&mut self, fiber: u32) -> &mut Vec<Value> {
        if fiber == self.current {
            &mut self.stack
        } else {
            &mut self.fibers[fiber as usize].stack
        }
    }

    /// Flatten references found at the root or inside the path of a place.
    fn flatten_place(&self, p: &Place) -> VResult<Place> {
        let mut place = p.clone();
        for _ in 0..64 {
            if place.cell.is_some() {
                return Ok(place);
            }
            let mut cur = match self.stk(place.fiber).get(place.root) {
                Some(v) => v,
                None => return Err(Trap::panic("dangling reference")),
            };
            if let Value::Ref(inner) = cur {
                let mut np = (**inner).clone();
                np.extend(&place.path);
                place = np;
                continue;
            }
            let mut found = None;
            for (i, el) in place.path.iter().enumerate() {
                if let PathElem::Slice(..) = el {
                    break;
                }
                cur = match step(cur, el) {
                    Some(v) => v,
                    None => return Err(Trap::panic("dangling reference")),
                };
                if let Value::Ref(inner) = cur {
                    found = Some((i, inner.clone()));
                    break;
                }
            }
            match found {
                None => return Ok(place),
                Some((i, inner)) => {
                    let mut np = (*inner).clone();
                    np.extend(&place.path[i + 1..]);
                    place = np;
                }
            }
        }
        Err(Trap::internal("reference cycle"))
    }

    /// Walk a place without following references; None if a reference is met
    /// at the root or inside the path (then the slow, flattening path is used).
    #[inline]
    fn walk(&self, p: &Place) -> Option<&Value> {
        if p.cell.is_some() {
            return None;
        }
        let mut cur = self.stk(p.fiber).get(p.root)?;
        for el in &p.path {
            if let Value::Ref(_) = cur {
                return None;
            }
            cur = step(cur, el)?;
        }
        Some(cur)
    }

    #[inline]
    fn is_flat(&self, p: &Place) -> bool {
        if p.cell.is_some() {
            return false;
        }
        let mut cur = match self.stk(p.fiber).get(p.root) {
            Some(v) => v,
            None => return false,
        };
        for el in &p.path {
            if let Value::Ref(_) = cur {
                return false;
            }
            cur = match step(cur, el) {
                Some(v) => v,
                None => return false,
            };
        }
        true
    }

    pub fn load_place(&self, p: &Place) -> VResult<Value> {
        if !matches!(self.stk(p.fiber).get(p.root), Some(Value::Ref(_))) {
            if let Some(v) = self.walk(p) {
                return Ok(v.clone());
            }
        }
        let place = self.flatten_place(p)?;
        if let Some(c) = &place.cell {
            let g = c.v.try_borrow().map_err(|_| Trap::panic("already mutably borrowed: BorrowError"))?;
            return read_path(&g, &place.path);
        }
        read_path(&self.stk(place.fiber)[place.root], &place.path)
    }

    /// The place of a `&mut v[a..b]` (through references to it), if `p` is one:
    /// its elements and length are read without copying the slice.
    fn slice_place(&self, p: &Rc<Place>) -> Option<(Rc<Place>, usize)> {
        let mut p = p;
        for _ in 0..64 {
            if let Some(PathElem::Slice(lo, hi)) = p.path.last() {
                return Some((p.clone(), hi - lo));
            }
            if p.cell.is_some() || !p.path.is_empty() {
                return None;
            }
            match self.stk(p.fiber).get(p.root) {
                Some(Value::Ref(inner)) => p = inner,
                _ => return None,
            }
        }
        None
    }

    /// Length of the vector or slice behind a place.
    pub(crate) fn vec_len(&self, p: &Place) -> VResult<usize> {
        if let Some(PathElem::Slice(lo, hi)) = p.path.last() {
            return Ok(hi - lo);
        }
        match self.deref(&self.load_place(p)?)? {
            Value::Vec(h) => Ok(h.v.len()),
            v => Err(type_err("vec", &v)),
        }
    }

    /// Length of the slice in a register that holds a `&mut v[a..b]`.
    fn slice_len(&self, v: &Value) -> Option<usize> {
        match v {
            Value::Ref(p) => self.slice_place(p).map(|(_, len)| len),
            _ => None,
        }
    }

    /// Field `i` of the value behind a place (without cloning the whole value).
    fn load_place_field(&self, p: &Place, i: u32) -> VResult<Option<Value>> {
        if !matches!(self.stk(p.fiber).get(p.root), Some(Value::Ref(_))) {
            if let Some(v) = self.walk(p) {
                if !matches!(v, Value::Ref(_)) {
                    return Ok(v.fields().and_then(|f| f.get(i as usize).cloned()));
                }
            }
        }
        let v = self.deref(&self.load_place(p)?)?;
        Ok(v.fields().and_then(|f| f.get(i as usize).cloned()))
    }

    pub fn with_place<R>(&mut self, p: &Place, f: impl FnOnce(&mut Value) -> VResult<R>) -> VResult<R> {
        if !matches!(self.stk(p.fiber).get(p.root), Some(Value::Ref(_))) && self.is_flat(p) {
            let mut cur: &mut Value = &mut self.stk_mut(p.fiber)[p.root];
            for el in &p.path {
                cur = step_mut(cur, el).ok_or_else(|| Trap::panic("dangling reference"))?;
            }
            return f(cur);
        }
        let place = self.flatten_place(p)?;
        if let Some(c) = &place.cell {
            let mut g = c.v.try_borrow_mut().map_err(|_| Trap::panic("already borrowed: BorrowMutError"))?;
            return write_path(&mut g, &place.path, f);
        }
        write_path(&mut self.stk_mut(place.fiber)[place.root], &place.path, f)
    }

    /// Store into field `i` of a local register's value, or of what it refers to.
    fn set_field(&mut self, base: usize, i: u32, v: Value) -> VResult<()> {
        let target: Option<Rc<Place>> = match &self.stack[base] {
            Value::Ref(p) => Some(p.clone()),
            _ => None,
        };
        let store = |slot: &mut Value| -> VResult<()> {
            match slot {
                Value::Tuple(h) | Value::Enum(_, h) => match Rc::make_mut(h).v.get_mut(i as usize) {
                    Some(x) => {
                        *x = v;
                        Ok(())
                    }
                    None => Err(Trap::internal("bad field store")),
                },
                other => Err(type_err("struct", other)),
            }
        };
        match target {
            None => store(&mut self.stack[base]),
            Some(p) => self.with_place(&p, store),
        }
    }

    /// Mutate the value a `&mut` argument refers to.
    pub fn with_mut<R>(&mut self, r: &Value, f: impl FnOnce(&mut Value) -> VResult<R>) -> VResult<R> {
        match r {
            Value::Ref(p) => {
                let p = p.clone();
                self.with_place(&p, f)
            }
            _ => Err(Trap::internal(format!("expected a mutable reference, found {}", r.kind()))),
        }
    }

    #[inline]
    pub fn deref(&self, v: &Value) -> VResult<Value> {
        match v {
            Value::Ref(p) => {
                let x = self.load_place(p)?;
                if let Value::Ref(_) | Value::Rc(_) = x {
                    return self.deref(&x);
                }
                Ok(x)
            }
            Value::Rc(c) => {
                let x = c.v.try_borrow().map_err(|_| Trap::panic("already mutably borrowed: BorrowError"))?.clone();
                if let Value::Ref(_) | Value::Rc(_) = x {
                    return self.deref(&x);
                }
                Ok(x)
            }
            _ => Ok(v.clone()),
        }
    }

    /// Follow `&mut` references only (an `Rc` stays an `Rc`).
    pub fn unref(&self, v: &Value) -> VResult<Value> {
        match v {
            Value::Ref(p) => {
                let x = self.load_place(p)?;
                if let Value::Ref(_) = x {
                    return self.unref(&x);
                }
                Ok(x)
            }
            _ => Ok(v.clone()),
        }
    }

    /// Release ownership held by a value going out of scope: `Rc` strong
    /// counts drop, and contents of the last owner are released recursively.
    pub fn release(&mut self, v: Value) {
        let mut work = vec![v];
        let mut budget = 1_000_000usize;
        while let Some(v) = work.pop() {
            budget = match budget.checked_sub(1) {
                Some(b) => b,
                None => break,
            };
            match v {
                Value::Rc(c) => {
                    let n = c.strong.get();
                    if n > 0 {
                        c.strong.set(n - 1);
                        if n == 1 {
                            let inner = std::mem::take(&mut *c.v.borrow_mut());
                            work.push(inner);
                        }
                    }
                }
                Value::Cell(c) => {
                    if Rc::strong_count(&c) == 1 {
                        let inner = std::mem::take(&mut *c.v.borrow_mut());
                        work.push(inner);
                    } else {
                        work.push(c.v.borrow().clone());
                    }
                }
                Value::Enum(SENDER_TAG, h) => {
                    if let Some(Value::Cell(c)) = h.v.first() {
                        if let Value::Tuple(t) = &mut *c.v.borrow_mut() {
                            let hv = Rc::make_mut(t);
                            if let Value::Int(n) = &mut hv.v[1] {
                                *n -= 1;
                            }
                        }
                    }
                    self.events += 1;
                }
                Value::Tuple(h) | Value::Vec(h) | Value::Enum(_, h) => {
                    if h.v.iter().any(holds_owner) {
                        work.extend(h.v.iter().cloned());
                    }
                }
                Value::Map(m) => {
                    for (k, x) in m.iter() {
                        if holds_owner(k) || holds_owner(x) {
                            work.push(k.clone());
                            work.push(x.clone());
                        }
                    }
                }
                Value::BMap(m) => {
                    for (k, x) in m.iter() {
                        if holds_owner(k) || holds_owner(x) {
                            work.push(k.clone());
                            work.push(x.clone());
                        }
                    }
                }
                Value::Weak(Some(h)) => {
                    h.weak.set(h.weak.get().saturating_sub(1));
                }
                Value::Closure(c) if c.owns && Rc::strong_count(&c) == 1 => {
                    work.extend(c.env.borrow_mut().drain(..));
                }
                _ => {}
            }
        }
    }

    /// Argument i of a native call, dereferenced.
    #[inline]
    pub fn arg(&self, a: Args, i: usize) -> VResult<Value> {
        self.deref(&self.stack[a.base + i])
    }
    #[inline]
    pub fn raw(&self, a: Args, i: usize) -> Value {
        self.stack[a.base + i].clone()
    }

    #[inline(always)]
    fn put_bool(&mut self, i: usize, v: bool) {
        let slot = &mut self.stack[i];
        if let Value::Bool(x) = slot {
            *x = v;
        } else {
            *slot = Value::Bool(v);
        }
    }

    #[inline(always)]
    fn int_at(&self, abs: usize) -> VResult<i64> {
        if let Value::Int(i) = self.stack[abs] {
            return Ok(i);
        }
        self.int_at_slow(abs)
    }
    #[cold]
    #[inline(never)]
    fn int_at_slow(&self, abs: usize) -> VResult<i64> {
        match self.deref(&self.stack[abs])? {
            Value::Int(i) => Ok(i),
            v => Err(type_err("int", &v)),
        }
    }
    #[inline(always)]
    fn float_at(&self, abs: usize) -> VResult<f64> {
        if let Value::Float(f) = self.stack[abs] {
            return Ok(f);
        }
        self.float_at_slow(abs)
    }
    #[cold]
    #[inline(never)]
    fn len_slow(&self, abs: usize) -> VResult<usize> {
        if let Some(len) = self.slice_len(&self.stack[abs]) {
            return Ok(len);
        }
        match self.deref(&self.stack[abs])? {
            Value::Vec(h) => Ok(h.v.len()),
            Value::Str(x) => Ok(x.s.len()),
            v => Err(type_err("vec", &v)),
        }
    }
    fn char_at_slow(&self, abs: usize) -> VResult<char> {
        match self.deref(&self.stack[abs])? {
            Value::Char(c) => Ok(c),
            v => Err(type_err("char", &v)),
        }
    }
    fn float_at_slow(&self, abs: usize) -> VResult<f64> {
        match self.deref(&self.stack[abs])? {
            Value::Float(f) => Ok(f),
            v => Err(type_err("float", &v)),
        }
    }
    #[inline(always)]
    fn bool_at(&self, abs: usize) -> VResult<bool> {
        if let Value::Bool(b) = self.stack[abs] {
            return Ok(b);
        }
        self.bool_at_slow(abs)
    }
    #[cold]
    #[inline(never)]
    fn bool_at_slow(&self, abs: usize) -> VResult<bool> {
        match self.deref(&self.stack[abs])? {
            Value::Bool(b) => Ok(b),
            v => Err(type_err("bool", &v)),
        }
    }

    // ------------------------------------------------------------------ calls

    fn push_frame(&mut self, func: u32, base: usize, ret: u32, closure: Option<Rc<Closure>>) -> VResult<()> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(Trap { kind: TrapKind::StackOverflow, pos: None });
        }
        let f = &self.prog.funcs[func as usize];
        let need = base + f.nregs as usize;
        if need > MAX_SLOTS {
            return Err(Trap { kind: TrapKind::StackOverflow, pos: None });
        }
        if self.stack.len() < need {
            self.stack.resize(need, Value::Unit);
        }
        if let Some(c) = &closure {
            let env = c.env.borrow();
            let np = f.nparams as usize;
            for (i, v) in env.iter().enumerate() {
                self.stack[base + np + i] = v.clone();
            }
        }
        // the frame keeps the closure only to write its captures back on return
        let extra = match closure {
            Some(c) if c.writeback => Extra::WriteBack(c),
            _ => Extra::None,
        };
        self.frames.push(Frame { func, pc: 0, base: base as u32, ret, extra });
        Ok(())
    }

    /// Call a function value (fn item or closure) from native code.
    pub fn call_value(&mut self, f: &Value, args: &[Value]) -> VResult<Value> {
        if self.native_depth >= MAX_NATIVE_DEPTH {
            return Err(Trap { kind: TrapKind::StackOverflow, pos: None });
        }
        let (func, closure) = match f {
            Value::Func(id) => (*id, None),
            Value::Closure(c) => (c.func, Some(c.clone())),
            _ => match self.deref(f)? {
                Value::Func(id) => (id, None),
                Value::Closure(c) => (c.func, Some(c)),
                v => return Err(type_err("function", &v)),
            },
        };
        let base = self.stack.len();
        for a in args {
            self.stack.push(a.clone());
        }
        let depth = self.frames.len();
        self.push_frame(func, base, NATIVE_RET, closure)?;
        self.native_depth += 1;
        let r = self.run(depth);
        self.native_depth -= 1;
        if r.is_err() {
            self.frames.truncate(depth);
            self.stack.truncate(base);
        }
        r?;
        Ok(std::mem::take(&mut self.native_ret))
    }

    pub fn call_func(&mut self, func: u32, args: &[Value]) -> VResult<Value> {
        self.call_value(&Value::Func(func), args)
    }

    /// Temporary stack slot for natives that need a place (e.g. `&mut Formatter`).
    pub fn push_temp(&mut self, v: Value) -> usize {
        self.stack.push(v);
        self.stack.len() - 1
    }
    pub fn pop_temp(&mut self, slot: usize) -> Value {
        let v = std::mem::take(&mut self.stack[slot]);
        self.stack.truncate(slot);
        v
    }

    pub fn run_main(&mut self) -> VResult<Value> {
        let main = self.prog.main;
        let r = self.check_interrupt().and_then(|_| self.push_frame(main, 0, NATIVE_RET, None)).and_then(|_| self.schedule_main());
        self.flush();
        r
    }

    // ------------------------------------------------------------------ fibers

    /// Run the main fiber; whenever it blocks, let the other fibers run.
    fn schedule_main(&mut self) -> VResult<Value> {
        self.fibers[0].active = true;
        loop {
            match self.run(0) {
                Ok(()) => return Ok(std::mem::take(&mut self.native_ret)),
                Err(t) if t.kind == TrapKind::Block => {
                    if !self.progress()? {
                        return Err(Trap { kind: TrapKind::Deadlock, pos: self.blocked_pos() });
                    }
                }
                Err(t) => return Err(t),
            }
        }
    }

    /// Check the external snapshot triggers (flag every time, file every 1024th call).
    #[cold]
    fn poll_snapshot(&mut self) {
        use std::sync::atomic::Ordering;
        self.snap_polls = self.snap_polls.wrapping_add(1);
        let flag = self.snap_trigger.flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
            || self.snap_trigger.signal_atomic.is_some_and(|f| f.load(Ordering::SeqCst) != 0);
        let file = self.snap_polls & 1023 == 1 && self.snap_trigger.file.as_ref().is_some_and(|p| p.exists());
        if flag || file {
            self.snap_fuel = u64::MAX;
        }
    }

    /// The fuel level at which `Op::Fuel` next takes its slow arm: every
    /// `FUEL_TICK` steps (memory, wall time, snapshot triggers), at the
    /// snapshot step, and at every checkpoint while a snapshot is pending.
    pub(crate) fn set_fuel_slow(&mut self) {
        self.fuel_slow = if self.fuel < self.snap_fuel { u64::MAX } else { self.snap_fuel.max(self.fuel.saturating_sub(FUEL_TICK)) };
    }

    /// A snapshot was requested but not taken yet.
    pub fn snapshot_pending(&self) -> bool {
        self.fuel < self.snap_fuel
    }

    /// Continue a restored VM (see `snapshot::restore`).
    pub fn resume_main(&mut self) -> VResult<Value> {
        let r = self.schedule_main();
        self.flush();
        r
    }

    fn blocked_pos(&self) -> Option<Pos> {
        let f = self.frames.last()?;
        self.prog.funcs[f.func as usize].spans.get(f.pc as usize).cloned()
    }

    fn swap_fiber(&mut self, id: u32) {
        let f = &mut self.fibers[id as usize];
        std::mem::swap(&mut self.frames, &mut f.frames);
        std::mem::swap(&mut self.stack, &mut f.stack);
        std::mem::swap(&mut self.native_depth, &mut f.native_depth);
    }

    /// Resume fiber `id` until it finishes or blocks at its top level.
    fn resume(&mut self, id: u32) -> VResult<Value> {
        let cur = self.current;
        self.swap_fiber(cur);
        self.swap_fiber(id);
        self.current = id;
        self.fibers[id as usize].active = true;
        let r = self.run(0);
        let v = std::mem::take(&mut self.native_ret);
        self.fibers[id as usize].active = false;
        self.swap_fiber(id);
        self.swap_fiber(cur);
        self.current = cur;
        r.map(|_| v)
    }

    /// Give every other runnable fiber one turn. Returns whether anything
    /// progressed (or the virtual clock could be advanced to a sleeper).
    pub fn run_others(&mut self) -> VResult<bool> {
        if let Some(calls) = &self.async_calls {
            calls.poll_timers();
        }
        let before = (self.events, self.fuel);
        let n = self.fibers.len();
        for id in 0..n as u32 {
            let f = &self.fibers[id as usize];
            if id == self.current
                || f.active
                || f.state != FiberState::Ready
                || self.async_calls.as_ref().is_some_and(|calls| calls.waiting(id))
            {
                continue;
            }
            if f.sleeping && f.wake_at > self.clock {
                continue;
            }
            match self.resume(id) {
                Ok(v) => {
                    self.finish_fiber(id, FiberState::Done(v));
                }
                Err(t) if t.kind == TrapKind::Block => {}
                Err(t) => match t.kind {
                    TrapKind::Panic(msg) => {
                        let at = match t.pos {
                            Some(p) => format!("{}:{}:{}", self.prog.file, p.line, p.col),
                            None => self.prog.file.clone(),
                        };
                        self.write_out(&format!("\nthread '<unnamed>' panicked at {}:\n{}\n", at, msg), true);
                        self.finish_fiber(id, FiberState::Panicked);
                    }
                    _ => return Err(t),
                },
            }
        }
        if (self.events, self.fuel) != before {
            return Ok(true);
        }
        // nobody could run: advance the virtual clock to the next sleeper
        let next =
            self.fibers.iter().filter(|f| f.sleeping && f.state == FiberState::Ready && f.wake_at > self.clock).map(|f| f.wake_at).min();
        match next {
            Some(t) => {
                self.clock = t;
                self.events += 1;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn finish_fiber(&mut self, id: u32, st: FiberState) {
        if st == FiberState::Panicked {
            self.unswap(id);
        }
        self.events += 1;
        let f = &mut self.fibers[id as usize];
        f.state = st;
        f.stack.clear();
        // the thread's closure owned its captures: release them (e.g. channel senders)
        if let Some(c) = f.closure.take() {
            let env: Vec<Value> = c.env.borrow_mut().drain(..).collect();
            for v in env {
                self.release(v);
            }
        }
    }

    /// A thread panicked inside borrow-by-swap calls: put the receivers back
    /// into places outside its own stack (a `Mutex`'s data, another thread's
    /// locals), innermost call first.
    fn unswap(&mut self, id: u32) {
        let frames = std::mem::take(&mut self.fibers[id as usize].frames);
        for fr in frames.iter().rev() {
            if let Extra::SwapPlace(p) = &fr.extra {
                if p.cell.is_none() && p.fiber == id {
                    continue;
                }
                let recv = std::mem::take(&mut self.fibers[id as usize].stack[fr.base as usize]);
                let _ = self.with_place(p, |slot| {
                    *slot = recv;
                    Ok(())
                });
            }
        }
    }

    /// Wait until `ready` holds: at the top level of a fiber this suspends the
    /// fiber (the blocking instruction is retried later); inside a callback it
    /// runs the other fibers in place.
    pub fn block_on(&mut self, ready: &dyn Fn(&Vm) -> bool) -> VResult<()> {
        self.block_on_ex(ready, true)
    }

    /// Like `block_on`, but never suspends: waits by running the other fibers
    /// in place (for natives that already had side effects).
    pub fn wait_in_place(&mut self, ready: &dyn Fn(&Vm) -> bool) -> VResult<()> {
        self.block_on_ex(ready, false)
    }

    fn block_on_ex(&mut self, ready: &dyn Fn(&Vm) -> bool, may_suspend: bool) -> VResult<()> {
        loop {
            if ready(self) {
                return Ok(());
            }
            if may_suspend && self.native_depth == 0 {
                return Err(Trap { kind: TrapKind::Block, pos: None });
            }
            if !self.progress()? {
                return Err(Trap { kind: TrapKind::Deadlock, pos: None });
            }
        }
    }

    fn progress(&mut self) -> VResult<bool> {
        let revision = self.async_calls.as_ref().map(|calls| calls.revision());
        if self.run_others()? {
            return Ok(true);
        }
        if let (Some(calls), Some(revision)) = (&self.async_calls, revision) {
            let calls = calls.clone();
            let changed = self.off_cpu(|vm| calls.wait_for_change(revision, vm.current, vm.deadline))?;
            self.check_interrupt()?;
            return Ok(changed);
        }
        Ok(false)
    }

    /// Do something that waits instead of computing, without a turn of the
    /// CPU pool. The error is a limit or a cancellation met while queueing for
    /// the next turn.
    pub(crate) fn off_cpu<R>(&mut self, wait: impl FnOnce(&mut Vm<'p>) -> R) -> VResult<R> {
        if let Some(turn) = &mut self.turn {
            turn.release();
        }
        let result = wait(self);
        self.queue_for_turn(crate::cpu::Turn::acquire)?;
        Ok(result)
    }

    /// Get a turn (`Turn::acquire`) or pass it on (`Turn::pass`).
    pub(crate) fn queue_for_turn(
        &mut self,
        queue: impl FnOnce(&mut crate::cpu::Turn, u64, Option<std::time::Instant>, &dyn Fn() -> bool) -> bool,
    ) -> VResult<()> {
        let Some(turn) = &mut self.turn else { return Ok(()) };
        let calls = &self.async_calls;
        if queue(turn, self.fuel, self.deadline, &|| calls.as_ref().is_some_and(|calls| calls.cancelled())) {
            return Ok(());
        }
        self.check_interrupt()?;
        Err(Trap::internal("the CPU pool gave no turn"))
    }

    fn check_interrupt(&self) -> VResult<()> {
        if self.deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            return Err(Trap { kind: TrapKind::Timeout, pos: None });
        }
        if self.async_calls.as_ref().is_some_and(|calls| calls.cancelled())
            || self.host.interrupt.as_ref().is_some_and(|hook| hook() == crate::engine::Interrupt::Stop)
        {
            return Err(Trap { kind: TrapKind::Interrupted, pos: None });
        }
        Ok(())
    }

    /// Start a fiber running closure `f`; returns its id.
    pub fn spawn_fiber(&mut self, f: &Value, scope: Option<u32>) -> VResult<u32> {
        let c = match self.deref(f)? {
            Value::Closure(c) => c,
            Value::Func(func) => Rc::new(Closure { func, env: std::cell::RefCell::new(vec![]), writeback: false, owns: false }),
            v => return Err(type_err("closure", &v)),
        };
        if self.fibers.len() >= 10_000 {
            return Err(Trap::panic("too many threads"));
        }
        let func = &self.prog.funcs[c.func as usize];
        let mut stack = vec![Value::Unit; func.nregs as usize];
        for (i, v) in c.env.borrow().iter().enumerate() {
            stack[func.nparams as usize + i] = v.clone();
        }
        let frames = vec![Frame { func: c.func, pc: 0, base: 0, ret: NATIVE_RET, extra: Extra::None }];
        self.fibers.push(Fiber {
            frames,
            stack,
            native_depth: 0,
            state: FiberState::Ready,
            wake_at: 0,
            sleeping: false,
            scope,
            active: false,
            closure: Some(c),
        });
        self.events += 1;
        Ok(self.fibers.len() as u32 - 1)
    }

    fn locate(&self, mut t: Trap) -> Trap {
        if t.pos.is_none() {
            if let Some(f) = self.frames.last() {
                let func = &self.prog.funcs[f.func as usize];
                let pc = (f.pc as usize).saturating_sub(1);
                if let Some(p) = func.spans.get(pc) {
                    t.pos = Some(*p);
                }
            }
        }
        t
    }

    // ------------------------------------------------------------------ main loop

    fn run(&mut self, stop: usize) -> VResult<()> {
        let prog: &'p Program = self.prog;
        // The hot loop owns the value stack in a local; it is handed back to
        // `self` around anything that may need it (natives, cold ops, frames).
        let mut st: Vec<Value> = std::mem::take(&mut self.stack);
        macro_rules! give {
            () => {
                self.stack = std::mem::take(&mut st)
            };
        }
        macro_rules! takeback {
            () => {
                st = std::mem::take(&mut self.stack)
            };
        }
        'outer: loop {
            let mut fi = self.frames.len() - 1;
            let (func_id, mut base, mut pc) = {
                let f = &self.frames[fi];
                (f.func, f.base as usize, f.pc as usize)
            };
            let mut func = &prog.funcs[func_id as usize];
            let mut code = &func.code[..];
            macro_rules! r {
                ($x:expr) => {
                    base + $x as usize
                };
            }
            macro_rules! tr {
                ($e:expr) => {
                    match $e {
                        Ok(v) => v,
                        Err(t) => {
                            if t.kind == TrapKind::Block || t.kind == TrapKind::Snapshot {
                                self.frames[fi].pc = (pc - 1) as u32;
                                give!();
                                return Err(t);
                            }
                            self.frames[fi].pc = pc as u32;
                            give!();
                            return Err(self.locate(t));
                        }
                    }
                };
            }
            macro_rules! with_self {
                ($e:expr) => {{
                    give!();
                    let res = $e;
                    takeback!();
                    tr!(res)
                }};
            }
            macro_rules! int {
                ($i:expr) => {
                    match st[$i] {
                        Value::Int(x) => x,
                        _ => with_self!(self.int_at_slow($i)),
                    }
                };
            }
            macro_rules! float {
                ($i:expr) => {
                    match st[$i] {
                        Value::Float(x) => x,
                        _ => with_self!(self.float_at_slow($i)),
                    }
                };
            }
            macro_rules! boolean {
                ($i:expr) => {
                    match st[$i] {
                        Value::Bool(x) => x,
                        _ => with_self!(self.bool_at_slow($i)),
                    }
                };
            }
            macro_rules! put {
                ($i:expr, $variant:ident, $v:expr) => {{
                    let v = $v;
                    let slot = &mut st[$i];
                    if let Value::$variant(x) = slot {
                        *x = v;
                    } else {
                        *slot = Value::$variant(v);
                    }
                }};
            }
            // store into a register; a scalar old value needs no drop glue call
            macro_rules! set {
                ($i:expr, $v:expr) => {{
                    let v = $v;
                    let slot = &mut st[$i];
                    if slot.is_scalar() {
                        std::mem::forget(std::mem::replace(slot, v));
                    } else {
                        *slot = v;
                    }
                }};
            }
            macro_rules! jmp_if {
                ($c:expr, $t:expr) => {
                    if $c {
                        pc = $t as usize;
                    }
                };
            }
            loop {
                pc += 1;
                // match on the instruction in place: binds only the fields, no copy of the whole op
                match code[pc - 1] {
                    Op::Fuel(n) if self.fuel > self.fuel_slow.saturating_add(n as u64) => {
                        // nothing due before `fuel_slow`: the periodic checks, a
                        // snapshot and running out of fuel all take the arm below
                        self.fuel -= n as u64;
                    }
                    Op::Fuel(n) => {
                        match self.fuel.checked_sub(n as u64) {
                            Some(f) => self.fuel = f,
                            None => {
                                self.fuel = 0;
                                tr!(Err(Trap { kind: TrapKind::Fuel, pos: None }));
                            }
                        }
                        self.mem_tick = self.mem_tick.wrapping_add(1);
                        {
                            if mem_exceeded() {
                                tr!(Err(Trap { kind: TrapKind::Memory, pos: None }));
                            }
                            tr!(self.check_interrupt());
                            if self.turn.as_ref().is_some_and(|turn| turn.expired(self.fuel)) {
                                tr!(self.queue_for_turn(crate::cpu::Turn::pass));
                            }
                            if self.snap_trigger.has_external_trigger() {
                                self.poll_snapshot();
                            }
                        }
                        if self.fuel < self.snap_fuel && self.can_snapshot() {
                            // undo this checkpoint: it runs again on resume
                            self.fuel += n as u64;
                            self.mem_tick = self.mem_tick.wrapping_sub(1);
                            tr!(Err(Trap { kind: TrapKind::Snapshot, pos: None }));
                        }
                        self.set_fuel_slow();
                    }
                    Op::Const(d, k) => set!(r!(d), self.consts[k as usize].clone()),
                    Op::Int(d, v) => put!(r!(d), Int, v),
                    Op::Unit(d) => set!(r!(d), Value::Unit),
                    Op::Move(d, s) => match st[r!(s)] {
                        Value::Int(i) => put!(r!(d), Int, i),
                        Value::Float(f) => put!(r!(d), Float, f),
                        Value::Bool(b) => put!(r!(d), Bool, b),
                        ref other => {
                            let v = other.clone();
                            set!(r!(d), v);
                        }
                    },
                    Op::IBin(o, t, d, a, b) => {
                        let x = int!(r!(a));
                        let y = int!(r!(b));
                        let v = match int_fast(o, t, x, y) {
                            Some(v) => v,
                            None => tr!(int_bin(o, t, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::IBinK(o, t, d, a, k) => {
                        let x = int!(r!(a));
                        let v = match int_fast(o, t, x, k as i64) {
                            Some(v) => v,
                            None => tr!(int_bin(o, t, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::IBinW(o, t, d, a, b) => {
                        let x = int!(r!(a));
                        let y = int!(r!(b));
                        put!(r!(d), Int, int_wrap(o, t, x, y));
                    }
                    Op::JmpICmpNot(o, t, a, b, target) => {
                        let x = int!(r!(a));
                        let y = int!(r!(b));
                        if !cmp_holds(o, cmp_int(t, x, y)) {
                            pc = target as usize;
                        }
                    }
                    Op::JmpICmpKNot(o, t, a, k, target) => {
                        let x = int!(r!(a));
                        if !cmp_holds(o, cmp_int(t, x, k as i64)) {
                            pc = target as usize;
                        }
                    }
                    // ---- P1 specialized forms (see `specialize`)
                    Op::AddS(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match x.checked_add(y) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Add, IntTy::I64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::SubS(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match x.checked_sub(y) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Sub, IntTy::I64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::MulS(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match x.checked_mul(y) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Mul, IntTy::I64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::AddU(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match (x as u64).checked_add(y as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Add, IntTy::U64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::SubU(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match (x as u64).checked_sub(y as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Sub, IntTy::U64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::MulU(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match (x as u64).checked_mul(y as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Mul, IntTy::U64, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::AddSK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match x.checked_add(k as i64) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Add, IntTy::I64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::SubSK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match x.checked_sub(k as i64) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Sub, IntTy::I64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::AddUK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match (x as u64).checked_add(k as i64 as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Add, IntTy::U64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::SubUK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match (x as u64).checked_sub(k as i64 as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Sub, IntTy::U64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::Add32(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match (x as i32).checked_add(y as i32) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Add, IntTy::I32, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::Sub32(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        let v = match (x as i32).checked_sub(y as i32) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Sub, IntTy::I32, x, y)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::Add32K(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match (x as i32).checked_add(k) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Add, IntTy::I32, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::Sub32K(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match (x as i32).checked_sub(k) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Sub, IntTy::I32, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::MulSK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match x.checked_mul(k as i64) {
                            Some(v) => v,
                            None => tr!(int_bin(IntOp::Mul, IntTy::I64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::MulUK(d, a, k) => {
                        let x = int!(r!(a));
                        let v = match (x as u64).checked_mul(k as i64 as u64) {
                            Some(v) => v as i64,
                            None => tr!(int_bin(IntOp::Mul, IntTy::U64, x, k as i64)),
                        };
                        put!(r!(d), Int, v);
                    }
                    Op::RemUK(d, a, k) => {
                        let x = int!(r!(a));
                        put!(r!(d), Int, ((x as u64) % (k as u64)) as i64);
                    }
                    Op::WAdd64(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        put!(r!(d), Int, x.wrapping_add(y));
                    }
                    Op::WSub64(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        put!(r!(d), Int, x.wrapping_sub(y));
                    }
                    Op::WMul64(d, a, b) => {
                        let (x, y) = (int!(r!(a)), int!(r!(b)));
                        put!(r!(d), Int, x.wrapping_mul(y));
                    }
                    Op::JmpEq(a, b, t) => jmp_if!(int!(r!(a)) == int!(r!(b)), t),
                    Op::JmpNe(a, b, t) => jmp_if!(int!(r!(a)) != int!(r!(b)), t),
                    Op::JmpLtS(a, b, t) => jmp_if!(int!(r!(a)) < int!(r!(b)), t),
                    Op::JmpLeS(a, b, t) => jmp_if!(int!(r!(a)) <= int!(r!(b)), t),
                    Op::JmpGtS(a, b, t) => jmp_if!(int!(r!(a)) > int!(r!(b)), t),
                    Op::JmpGeS(a, b, t) => jmp_if!(int!(r!(a)) >= int!(r!(b)), t),
                    Op::JmpLtU(a, b, t) => jmp_if!((int!(r!(a)) as u64) < (int!(r!(b)) as u64), t),
                    Op::JmpLeU(a, b, t) => jmp_if!((int!(r!(a)) as u64) <= (int!(r!(b)) as u64), t),
                    Op::JmpGtU(a, b, t) => jmp_if!((int!(r!(a)) as u64) > (int!(r!(b)) as u64), t),
                    Op::JmpGeU(a, b, t) => jmp_if!((int!(r!(a)) as u64) >= (int!(r!(b)) as u64), t),
                    Op::JmpEqK(a, k, t) => jmp_if!(int!(r!(a)) == k as i64, t),
                    Op::JmpNeK(a, k, t) => jmp_if!(int!(r!(a)) != k as i64, t),
                    Op::JmpLtSK(a, k, t) => jmp_if!(int!(r!(a)) < k as i64, t),
                    Op::JmpLeSK(a, k, t) => jmp_if!(int!(r!(a)) <= k as i64, t),
                    Op::JmpGtSK(a, k, t) => jmp_if!(int!(r!(a)) > k as i64, t),
                    Op::JmpGeSK(a, k, t) => jmp_if!(int!(r!(a)) >= k as i64, t),
                    Op::JmpLtUK(a, k, t) => jmp_if!((int!(r!(a)) as u64) < (k as i64 as u64), t),
                    Op::JmpLeUK(a, k, t) => jmp_if!((int!(r!(a)) as u64) <= (k as i64 as u64), t),
                    Op::JmpGtUK(a, k, t) => jmp_if!((int!(r!(a)) as u64) > (k as i64 as u64), t),
                    Op::JmpGeUK(a, k, t) => jmp_if!((int!(r!(a)) as u64) >= (k as i64 as u64), t),
                    Op::FBin(o, t, d, a, b) => {
                        let x = float!(r!(a));
                        let y = float!(r!(b));
                        let v = match o {
                            IntOp::Add => x + y,
                            IntOp::Sub => x - y,
                            IntOp::Mul => x * y,
                            IntOp::Div => x / y,
                            IntOp::Rem => x % y,
                            _ => tr!(Err(Trap::internal("bad float op"))),
                        };
                        put!(r!(d), Float, round_f(t, v));
                    }
                    Op::ICmp(o, t, d, a, b) => {
                        let x = int!(r!(a));
                        let y = int!(r!(b));
                        put!(r!(d), Bool, cmp_holds(o, cmp_int(t, x, y)));
                    }
                    Op::FCmp(o, d, a, b) => {
                        let x = float!(r!(a));
                        let y = float!(r!(b));
                        let res = match x.partial_cmp(&y) {
                            Some(ord) => cmp_holds(o, ord),
                            None => o == CmpOp::Ne,
                        };
                        put!(r!(d), Bool, res);
                    }
                    Op::FAdd(d, a, b) => {
                        let v = float!(r!(a)) + float!(r!(b));
                        put!(r!(d), Float, v);
                    }
                    Op::FSub(d, a, b) => {
                        let v = float!(r!(a)) - float!(r!(b));
                        put!(r!(d), Float, v);
                    }
                    Op::FMul(d, a, b) => {
                        let v = float!(r!(a)) * float!(r!(b));
                        put!(r!(d), Float, v);
                    }
                    Op::FDiv(d, a, b) => {
                        let v = float!(r!(a)) / float!(r!(b));
                        put!(r!(d), Float, v);
                    }
                    Op::FNeg(d, s) => {
                        let v = -float!(r!(s));
                        put!(r!(d), Float, v);
                    }
                    Op::JmpFCmp(o, when, a, b, t) => {
                        let x = float!(r!(a));
                        let y = float!(r!(b));
                        let res = match x.partial_cmp(&y) {
                            Some(ord) => cmp_holds(o, ord),
                            None => o == CmpOp::Ne,
                        };
                        jmp_if!(res == when, t);
                    }
                    Op::JmpLenNot(o, a, v, t) => {
                        let len = match &st[r!(v)] {
                            Value::Vec(h) => h.v.len(),
                            Value::Str(x) => x.s.len(),
                            Value::Ref(p) if p.cell.is_none() && p.path.is_empty() && p.fiber == self.current => match st.get(p.root) {
                                Some(Value::Vec(h)) => h.v.len(),
                                Some(Value::Str(x)) => x.s.len(),
                                _ => with_self!(self.len_slow(r!(v))),
                            },
                            _ => with_self!(self.len_slow(r!(v))),
                        };
                        let x = int!(r!(a)) as u64;
                        jmp_if!(!cmp_holds(o, x.cmp(&(len as u64))), t);
                    }
                    Op::JmpCCmp(o, when, a, b, t) => {
                        let x = match st[r!(a)] {
                            Value::Char(c) => c,
                            _ => with_self!(self.char_at_slow(r!(a))),
                        };
                        let y = match st[r!(b)] {
                            Value::Char(c) => c,
                            _ => with_self!(self.char_at_slow(r!(b))),
                        };
                        jmp_if!(cmp_holds(o, x.cmp(&y)) == when, t);
                    }
                    Op::JmpCCmpK(o, when, a, k, t) => {
                        let x = match st[r!(a)] {
                            Value::Char(c) => c as u32,
                            _ => with_self!(self.char_at_slow(r!(a))) as u32,
                        };
                        jmp_if!(cmp_holds(o, x.cmp(&k)) == when, t);
                    }
                    Op::JmpFCmpK(o, when, a, k, t) => {
                        let x = float!(r!(a));
                        let y = match prog.consts[k as usize] {
                            crate::bytecode::Constant::Float(y) => y,
                            _ => tr!(Err(Trap::internal("bad float constant"))),
                        };
                        let res = match x.partial_cmp(&y) {
                            Some(ord) => cmp_holds(o, ord),
                            None => o == CmpOp::Ne,
                        };
                        jmp_if!(res == when, t);
                    }
                    Op::Jmp(t) => pc = t as usize,
                    Op::JmpIf(c, t) => {
                        if boolean!(r!(c)) {
                            pc = t as usize;
                        }
                    }
                    Op::JmpIfNot(c, t) => {
                        if !boolean!(r!(c)) {
                            pc = t as usize;
                        }
                    }
                    Op::Call(f, a, _n, d) => {
                        self.frames[fi].pc = pc as u32;
                        let callee = &prog.funcs[f as usize];
                        let nb = r!(a);
                        let need = nb + callee.nregs as usize;
                        if self.frames.len() >= MAX_FRAMES || need > MAX_SLOTS {
                            tr!(Err(Trap { kind: TrapKind::StackOverflow, pos: None }));
                        }
                        if st.len() < need {
                            st.resize(need, Value::Unit);
                        }
                        self.frames.push(Frame { func: f, pc: 0, base: nb as u32, ret: r!(d) as u32, extra: Extra::None });
                        // enter the callee directly (what `continue 'outer` would reload)
                        fi += 1;
                        base = nb;
                        pc = 0;
                        func = callee;
                        code = &callee.code[..];
                    }
                    Op::CallSwap(f, a, _n, d, src) => {
                        self.frames[fi].pc = pc as u32;
                        let callee = &prog.funcs[f as usize];
                        let nb = r!(a);
                        let need = nb + callee.nregs as usize;
                        if self.frames.len() >= MAX_FRAMES || need > MAX_SLOTS {
                            tr!(Err(Trap { kind: TrapKind::StackOverflow, pos: None }));
                        }
                        if st.len() < need {
                            st.resize(need, Value::Unit);
                        }
                        let s = r!(src);
                        let extra = match &st[s] {
                            Value::Ref(p) => {
                                let p = p.clone();
                                give!();
                                let res = self.with_place(&p, |slot| Ok(std::mem::take(slot)));
                                takeback!();
                                st[nb] = tr!(res);
                                Extra::SwapPlace(p)
                            }
                            _ => {
                                st[nb] = std::mem::take(&mut st[s]);
                                Extra::SwapSlot(s as u32)
                            }
                        };
                        self.frames.push(Frame { func: f, pc: 0, base: nb as u32, ret: r!(d) as u32, extra });
                        fi += 1;
                        base = nb;
                        pc = 0;
                        func = callee;
                        code = &callee.code[..];
                    }
                    Op::CallValue(fr, a, _n, d) => {
                        self.frames[fi].pc = pc as u32;
                        // fast path: a fn item or a closure in the register itself
                        let (f, clo) = match &st[r!(fr)] {
                            Value::Func(f) => (*f, None),
                            Value::Closure(c) => (c.func, Some(c.clone())),
                            _ => (u32::MAX, None),
                        };
                        if f != u32::MAX {
                            let callee = &prog.funcs[f as usize];
                            let nb = r!(a);
                            let need = nb + callee.nregs as usize;
                            if self.frames.len() >= MAX_FRAMES || need > MAX_SLOTS {
                                tr!(Err(Trap { kind: TrapKind::StackOverflow, pos: None }));
                            }
                            if st.len() < need {
                                st.resize(need, Value::Unit);
                            }
                            if let Some(c) = &clo {
                                let np = nb + callee.nparams as usize;
                                for (i, v) in c.env.borrow().iter().enumerate() {
                                    st[np + i] = v.clone();
                                }
                            }
                            let extra = match clo {
                                Some(c) if c.writeback => Extra::WriteBack(c),
                                _ => Extra::None,
                            };
                            self.frames.push(Frame { func: f, pc: 0, base: nb as u32, ret: r!(d) as u32, extra });
                            continue 'outer;
                        }
                        let fv = match &st[r!(fr)] {
                            Value::Ref(_) => with_self!(self.deref(&self.stack[r!(fr)])),
                            v => v.clone(),
                        };
                        give!();
                        let res = match fv {
                            Value::Func(f) => self.push_frame(f, r!(a), r!(d) as u32, None),
                            Value::Closure(c) => self.push_frame(c.func, r!(a), r!(d) as u32, Some(c.clone())),
                            v => Err(type_err("function", &v)),
                        };
                        takeback!();
                        tr!(res);
                        continue 'outer;
                    }
                    Op::Native(id, a, n, d, aux) => {
                        self.frames[fi].pc = pc as u32;
                        let f = prog.natives[id as usize].1;
                        let v = with_self!(f(self, Args { base: r!(a), n: n as usize }, aux));
                        set!(r!(d), v);
                    }
                    Op::Ret(s) => {
                        let v = std::mem::take(&mut st[r!(s)]);
                        let Frame { func: fr_func, base: fr_base, ret: fr_ret, extra, .. } = self.frames.pop().unwrap();
                        // consumed by value: no drop glue call for the common `Extra::None`
                        match extra {
                            Extra::None => {}
                            Extra::WriteBack(c) => {
                                let np = prog.funcs[fr_func as usize].nparams as usize;
                                let mut env = c.env.borrow_mut();
                                for (i, slot) in env.iter_mut().enumerate() {
                                    *slot = std::mem::take(&mut st[fr_base as usize + np + i]);
                                }
                            }
                            Extra::SwapSlot(abs) => {
                                let recv = std::mem::take(&mut st[fr_base as usize]);
                                st[abs as usize] = recv;
                            }
                            Extra::SwapPlace(p) => {
                                let recv = std::mem::take(&mut st[fr_base as usize]);
                                give!();
                                let res = self.with_place(&p, |slot| {
                                    *slot = recv;
                                    Ok(())
                                });
                                if let Err(t) = res {
                                    // the frame is gone: report at the caller
                                    return Err(self.locate(t));
                                }
                                takeback!();
                            }
                        }
                        if fr_ret == NATIVE_RET {
                            self.native_ret = v;
                            st.truncate(fr_base as usize);
                        } else {
                            // registers of the finished frame are dead: release heap values
                            match &func.heap_regs {
                                Some(regs) => {
                                    for &r in regs {
                                        let slot = &mut st[fr_base as usize + r as usize];
                                        if !slot.is_scalar() {
                                            *slot = Value::Unit;
                                        }
                                    }
                                }
                                None => {
                                    let fend = (fr_base as usize + func.nregs as usize).min(st.len());
                                    for slot in &mut st[fr_base as usize..fend] {
                                        if !matches!(slot, Value::Unit | Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Char(_))
                                        {
                                            *slot = Value::Unit;
                                        }
                                    }
                                }
                            }
                            match (&mut st[fr_ret as usize], &v) {
                                (Value::Int(x), Value::Int(y)) => *x = *y,
                                (slot, _) => {
                                    if slot.is_scalar() {
                                        std::mem::forget(std::mem::replace(slot, v));
                                    } else {
                                        *slot = v;
                                    }
                                }
                            }
                        }
                        if self.frames.len() <= stop {
                            give!();
                            return Ok(());
                        }
                        continue 'outer;
                    }
                    Op::Field(d, s, i) => {
                        let v = match &st[r!(s)] {
                            // scalar fields: no clone and no drop of the old register value
                            Value::Tuple(h) | Value::Enum(_, h) => match h.v.get(i as usize) {
                                Some(Value::Float(f)) => {
                                    let f = *f;
                                    put!(r!(d), Float, f);
                                    continue;
                                }
                                Some(Value::Int(x)) => {
                                    let x = *x;
                                    put!(r!(d), Int, x);
                                    continue;
                                }
                                other => other.cloned(),
                            },
                            Value::Ref(_) | Value::Rc(_) => {
                                give!();
                                let res = match &self.stack[r!(s)] {
                                    Value::Ref(p) => self.load_place_field(p, i),
                                    v => self.deref(v).map(|x| x.fields().and_then(|f| f.get(i as usize).cloned())),
                                };
                                takeback!();
                                tr!(res)
                            }
                            _ => None,
                        };
                        let v = match v {
                            Some(v) => v,
                            None => tr!(Err(Trap::internal(format!("bad field access {}", i)))),
                        };
                        set!(r!(d), v);
                    }
                    Op::IsTag(d, s, tag) => {
                        let t = match &st[r!(s)] {
                            Value::Variant(t) | Value::Enum(t, _) => *t,
                            _ => {
                                give!();
                                let res = self.deref(&self.stack[r!(s)]).and_then(|v| v.tag().ok_or_else(|| type_err("enum", &v)));
                                takeback!();
                                tr!(res)
                            }
                        };
                        put!(r!(d), Bool, t == tag);
                    }
                    Op::SetField(b, i, s) => {
                        let v = std::mem::take(&mut st[r!(s)]);
                        // fast path: the local holds the struct itself
                        let slot = match &mut st[r!(b)] {
                            Value::Tuple(h) | Value::Enum(_, h) => Rc::make_mut(h).v.get_mut(i as usize),
                            _ => None,
                        };
                        match slot {
                            Some(x) => match (x, v) {
                                (Value::Float(x), Value::Float(y)) => *x = y,
                                (Value::Int(x), Value::Int(y)) => *x = y,
                                (x, v) => *x = v,
                            },
                            None => with_self!(self.set_field(r!(b), i, v)),
                        }
                    }
                    Op::TakeElem(d, v, i) => {
                        let idx = match st[r!(i)] {
                            Value::Int(x) => x as usize,
                            _ => usize::MAX,
                        };
                        let e = match &mut st[r!(v)] {
                            Value::Vec(h) => Rc::make_mut(h).v.get_mut(idx).map(std::mem::take),
                            _ => None,
                        };
                        match e {
                            Some(e) => set!(r!(d), e),
                            None => tr!(Err(Trap::internal("bad element take"))),
                        }
                    }
                    Op::PutElem(v, i, s) => {
                        let e = std::mem::take(&mut st[r!(s)]);
                        let idx = match st[r!(i)] {
                            Value::Int(x) => x as usize,
                            _ => usize::MAX,
                        };
                        let slot = match &mut st[r!(v)] {
                            Value::Vec(h) => Rc::make_mut(h).v.get_mut(idx),
                            _ => None,
                        };
                        match slot {
                            Some(x) => *x = e,
                            None => tr!(Err(Trap::internal("bad element put"))),
                        }
                    }
                    Op::IterNext(d, it, target) => {
                        // leaf iterators (`s.chars()`, a Vec's items) step here: one
                        // fuel step per element as `iter_next` charges, no stack hand-off
                        let leaf = match &st[r!(it)] {
                            Value::Iter(rc) => {
                                rc.try_borrow().map(|o| matches!(*o, IterObj::Chars { .. } | IterObj::Seq { .. })).unwrap_or(false)
                            }
                            _ => false,
                        };
                        if leaf && self.fuel > 0 {
                            self.fuel -= 1;
                            let next = match &st[r!(it)] {
                                Value::Iter(rc) => match &mut *rc.borrow_mut() {
                                    IterObj::Chars { s, front, back } => {
                                        if *front >= *back {
                                            None
                                        } else {
                                            let c = s.s[*front..].chars().next().unwrap_or('\0');
                                            *front += c.len_utf8();
                                            Some(Value::Char(c))
                                        }
                                    }
                                    IterObj::Seq { items, front, back } => {
                                        if *front >= *back {
                                            None
                                        } else {
                                            let v = items.v[*front].clone();
                                            *front += 1;
                                            Some(v)
                                        }
                                    }
                                    _ => None,
                                },
                                _ => None,
                            };
                            match next {
                                Some(v) => st[r!(d)] = v,
                                None => pc = target as usize,
                            }
                            continue;
                        }
                        self.frames[fi].pc = pc as u32;
                        let itv = st[r!(it)].clone();
                        let next = with_self!(self.iter_next_value(&itv));
                        match next {
                            Some(v) => st[r!(d)] = v,
                            None => pc = target as usize,
                        }
                    }
                    // `==`/`<`… on chars and bools as a value (not a branch)
                    Op::VCmp(o, d, a, b) => {
                        let fast = match (&st[r!(a)], &st[r!(b)]) {
                            (Value::Char(x), Value::Char(y)) => Some(cmp_holds(o, x.cmp(y))),
                            (Value::Bool(x), Value::Bool(y)) => Some(cmp_holds(o, x.cmp(y))),
                            _ => None,
                        };
                        match fast {
                            Some(res) => set!(r!(d), Value::Bool(res)),
                            None => {
                                self.frames[fi].pc = pc as u32;
                                with_self!(self.exec_cold(code[pc - 1], base));
                            }
                        }
                    }
                    Op::RefLocal(d, s) => {
                        let v = match &st[r!(s)] {
                            Value::Ref(p) => Value::Ref(p.clone()),
                            _ => Value::Ref(self.local_ref(r!(s))),
                        };
                        set!(r!(d), v);
                    }
                    // `v[i]` and `v.len()` on a Vec or on a reference to a local
                    // Vec of this fiber: no clone of the Vec; anything else (and
                    // an index out of bounds) takes the cold path
                    Op::Index(d, b, i) => {
                        let fast = match (&st[r!(b)], &st[r!(i)]) {
                            (Value::Vec(h), Value::Int(x)) => h.v.get(*x as u64 as usize).cloned(),
                            (Value::Ref(p), Value::Int(x)) if p.cell.is_none() && p.path.is_empty() && p.fiber == self.current => {
                                match st.get(p.root) {
                                    Some(Value::Vec(h)) => h.v.get(*x as u64 as usize).cloned(),
                                    _ => None,
                                }
                            }
                            _ => None,
                        };
                        match fast {
                            Some(v) => set!(r!(d), v),
                            None => {
                                self.frames[fi].pc = pc as u32;
                                with_self!(self.exec_cold(code[pc - 1], base));
                            }
                        }
                    }
                    Op::Len(d, s) => {
                        let fast = match &st[r!(s)] {
                            Value::Vec(h) => Some(h.v.len()),
                            Value::Str(x) => Some(x.s.len()),
                            Value::Ref(p) if p.cell.is_none() && p.path.is_empty() && p.fiber == self.current => match st.get(p.root) {
                                Some(Value::Vec(h)) => Some(h.v.len()),
                                Some(Value::Str(x)) => Some(x.s.len()),
                                _ => None,
                            },
                            _ => None,
                        };
                        match fast {
                            Some(n) => set!(r!(d), Value::Int(n as i64)),
                            None => {
                                self.frames[fi].pc = pc as u32;
                                with_self!(self.exec_cold(code[pc - 1], base));
                            }
                        }
                    }
                    _ => {
                        self.frames[fi].pc = pc as u32;
                        with_self!(self.exec_cold(code[pc - 1], base));
                    }
                }
            }
        }
    }

    /// Rarely executed opcodes, kept out of the hot dispatch loop.
    #[inline(never)]
    fn exec_cold(&mut self, op: Op, base: usize) -> VResult<()> {
        let prog: &'p Program = self.prog;
        let _ = prog;
        macro_rules! r {
            ($x:expr) => {
                base + $x as usize
            };
        }
        macro_rules! tr {
            ($e:expr) => {
                $e?
            };
        }
        match op {
            Op::Take(d, s) => {
                let v = std::mem::take(&mut self.stack[r!(s)]);
                self.stack[r!(d)] = v;
            }
            Op::Load(d, s) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                self.stack[r!(d)] = v;
            }
            Op::VCmp(o, d, a, b) => {
                let x = tr!(self.deref(&self.stack[r!(a)]));
                let y = tr!(self.deref(&self.stack[r!(b)]));
                let res = match o {
                    CmpOp::Eq => x == y,
                    CmpOp::Ne => x != y,
                    _ => match partial_cmp_values(&x, &y) {
                        Some(ord) => cmp_holds(o, ord),
                        None => false,
                    },
                };
                self.put_bool(r!(d), res);
            }
            Op::INeg(t, d, s) => {
                let x = tr!(self.int_at(r!(s)));
                let v = tr!(narrow(t, -widen(t, x)).ok_or_else(|| Trap::panic("attempt to negate with overflow")));
                self.stack[r!(d)] = Value::Int(v);
            }
            Op::FNeg(d, s) => {
                let x = tr!(self.float_at(r!(s)));
                self.stack[r!(d)] = Value::Float(-x);
            }
            Op::Not(d, s) => {
                let x = tr!(self.bool_at(r!(s)));
                self.stack[r!(d)] = Value::Bool(!x);
            }
            Op::INot(t, d, s) => {
                let x = tr!(self.int_at(r!(s)));
                self.stack[r!(d)] = Value::Int(wrap(t, (!x) as i128));
            }
            Op::Cast(from, to, d, s) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                let out = tr!(cast(from, to, &v));
                self.stack[r!(d)] = out;
            }
            Op::StrAdd(d, a, b) => {
                let x = tr!(self.deref(&self.stack[r!(a)]));
                let y = tr!(self.deref(&self.stack[r!(b)]));
                let out = match (x, y) {
                    (Value::Str(mut s), Value::Str(t)) => {
                        tr!(self.charge(t.s.len() as u64 / 16));
                        let h = Rc::make_mut(&mut s);
                        h.s.push_str(&t.s);
                        h.recharge();
                        Value::Str(s)
                    }
                    (x, _) => tr!(Err(type_err("str", &x))),
                };
                self.stack[r!(d)] = out;
            }
            Op::MakeTuple(d, b, n) => {
                let mut v = Vec::with_capacity(n as usize);
                for i in 0..n {
                    v.push(std::mem::take(&mut self.stack[r!(b + i)]));
                }
                self.stack[r!(d)] = Value::tuple(v);
            }
            Op::MakeVec(d, b, n) => {
                let mut v = Vec::with_capacity(n as usize);
                for i in 0..n {
                    v.push(std::mem::take(&mut self.stack[r!(b + i)]));
                }
                self.stack[r!(d)] = Value::vec(v);
            }
            Op::MakeEnum(d, tag, b, n) => {
                let mut v = Vec::with_capacity(n as usize);
                for i in 0..n {
                    v.push(std::mem::take(&mut self.stack[r!(b + i)]));
                }
                self.stack[r!(d)] = Value::Enum(tag, Rc::new(HVec::new(v)));
            }
            Op::Variant(d, tag) => self.stack[r!(d)] = Value::Variant(tag),
            Op::MakeClosure(d, f, b, n, wb) => {
                let mut env = Vec::with_capacity(n as usize);
                for i in 0..n {
                    env.push(self.stack[r!(b + i)].clone());
                }
                self.stack[r!(d)] = Value::Closure(Rc::new(Closure {
                    func: f,
                    env: std::cell::RefCell::new(env),
                    writeback: wb & 1 != 0,
                    owns: wb & 2 != 0,
                }));
            }
            Op::FuncRef(d, f) => self.stack[r!(d)] = Value::Func(f),
            Op::Proj(d, s, i) => {
                let v = match &self.stack[r!(s)] {
                    Value::Ref(p) => {
                        let mut np = (**p).clone();
                        np.push(PathElem::Field(i));
                        Some(Value::Ref(Rc::new(np)))
                    }
                    Value::Tuple(h) | Value::Enum(_, h) => h.v.get(i as usize).cloned(),
                    Value::Rc(_) => {
                        let d = self.deref(&self.stack[r!(s)])?;
                        d.fields().and_then(|f| f.get(i as usize).cloned())
                    }
                    _ => None,
                };
                let v = tr!(v.ok_or_else(|| Trap::internal("bad projection")));
                self.stack[r!(d)] = v;
            }
            Op::Unref(d, s) => {
                let v = tr!(self.unref(&self.stack[r!(s)]));
                self.stack[r!(d)] = v;
            }
            Op::Drop(s) => {
                let v = std::mem::take(&mut self.stack[r!(s)]);
                self.release(v);
            }
            Op::ProjDeref(d, s) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                self.stack[r!(d)] = v;
            }
            Op::Tag(d, s) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                let t = tr!(v.tag().ok_or_else(|| type_err("enum", &v)));
                self.stack[r!(d)] = Value::Int(t as i64);
            }
            Op::Index(d, b, i) => {
                let idx = tr!(self.int_at(r!(i))) as u64 as usize;
                let slice = match &self.stack[r!(b)] {
                    Value::Ref(p) => self.slice_place(p),
                    _ => None,
                };
                if let Some((place, len)) = slice {
                    let mut element = (*place).clone();
                    tr!(check_index(len, idx));
                    element.push(PathElem::Index(idx));
                    self.stack[r!(d)] = tr!(self.load_place(&element));
                    return Ok(());
                }
                let v = match &self.stack[r!(b)] {
                    Value::Vec(h) => index_vec(&h.v, idx),
                    v @ (Value::Ref(_) | Value::Rc(_)) => {
                        let x = tr!(self.deref(v));
                        match x {
                            Value::Vec(h) => index_vec(&h.v, idx),
                            v => Err(type_err("vec", &v)),
                        }
                    }
                    v => Err(type_err("vec", v)),
                };
                let v = tr!(v);
                self.stack[r!(d)] = v;
            }
            Op::ProjIndex(d, s, i, from_end) => {
                let v = match &self.stack[r!(s)] {
                    Value::Ref(p) => {
                        let len = tr!(self.vec_len(p));
                        let idx = if from_end { len - 1 - i as usize } else { i as usize };
                        let mut np = (**p).clone();
                        np.push(PathElem::Index(idx));
                        Value::Ref(Rc::new(np))
                    }
                    Value::Vec(h) => {
                        let idx = if from_end { h.v.len() - 1 - i as usize } else { i as usize };
                        h.v[idx].clone()
                    }
                    v => tr!(Err(type_err("slice", v))),
                };
                self.stack[r!(d)] = v;
            }
            Op::ProjSlice(d, s, from, from_end) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                let out = match v {
                    Value::Vec(h) => {
                        let end = h.v.len() - from_end as usize;
                        Value::vec(h.v[from as usize..end].to_vec())
                    }
                    v => tr!(Err(type_err("slice", &v))),
                };
                self.stack[r!(d)] = out;
            }
            Op::Len(d, s) => {
                let n = tr!(self.len_slow(r!(s)));
                self.stack[r!(d)] = Value::Int(n as i64);
            }
            Op::RefLocal(d, s) => {
                let v = match &self.stack[r!(s)] {
                    Value::Ref(p) => Value::Ref(p.clone()),
                    _ => Value::Ref(self.local_ref(r!(s))),
                };
                self.stack[r!(d)] = v;
            }
            Op::RefField(d, s, i) => {
                let v = match &self.stack[r!(s)] {
                    Value::Ref(p) => {
                        let mut np = (**p).clone();
                        np.push(PathElem::Field(i));
                        Value::Ref(Rc::new(np))
                    }
                    v => tr!(Err(type_err("reference", v))),
                };
                self.stack[r!(d)] = v;
            }
            Op::RefIndex(d, s, i) => {
                let idx = tr!(self.int_at(r!(i))) as u64 as usize;
                let (mut np, len) = match &self.stack[r!(s)] {
                    Value::Ref(p) => match self.slice_place(p) {
                        Some((slice, len)) => ((*slice).clone(), len),
                        None => ((**p).clone(), tr!(self.vec_len(p))),
                    },
                    v => tr!(Err(type_err("reference", v))),
                };
                tr!(check_index(len, idx));
                np.push(PathElem::Index(idx));
                self.stack[r!(d)] = Value::Ref(Rc::new(np));
            }
            Op::StoreRef(rr, s) => {
                let v = std::mem::take(&mut self.stack[r!(s)]);
                let refv = self.stack[r!(rr)].clone();
                tr!(self.with_mut(&refv, |slot| {
                    *slot = v;
                    Ok(())
                }));
            }
            Op::Format(d, fi2, a) => {
                let s = tr!(self.format(fi2, r!(a)));
                self.stack[r!(d)] = Value::str(s);
            }
            Op::Print(s, err) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                if let Value::Str(h) = v {
                    self.write_out(&h.s, err);
                }
            }
            Op::Panic(s) => {
                let v = tr!(self.deref(&self.stack[r!(s)]));
                let msg = match v {
                    Value::Str(h) => h.s.clone(),
                    _ => "explicit panic".to_string(),
                };
                tr!(Err(Trap::panic(msg)));
            }
            Op::IntoIter(d, s, kind) => {
                let v = self.stack[r!(s)].clone();
                let it = tr!(self.into_iter(v, kind));
                self.stack[r!(d)] = it;
            }
            Op::Unreachable => {
                tr!(Err(Trap::internal("entered unreachable code: no match arm matched")));
            }
            _ => return Err(Trap::internal("bad opcode dispatch")),
        }
        Ok(())
    }

    pub fn iter_next_value(&mut self, it: &Value) -> VResult<Option<Value>> {
        match it {
            Value::Iter(rc) => {
                if let Ok(mut b) = rc.try_borrow_mut() {
                    match &mut *b {
                        IterObj::Chars { s, front, back } => {
                            self.charge(1)?;
                            if *front >= *back {
                                return Ok(None);
                            }
                            let c = s.s[*front..].chars().next().unwrap_or('\0');
                            *front += c.len_utf8();
                            return Ok(Some(Value::Char(c)));
                        }
                        IterObj::Seq { items, front, back } => {
                            self.charge(1)?;
                            if *front >= *back {
                                return Ok(None);
                            }
                            let v = items.v[*front].clone();
                            *front += 1;
                            return Ok(Some(v));
                        }
                        _ => {}
                    }
                }
                let mut obj = match rc.try_borrow_mut() {
                    Ok(mut b) => std::mem::replace(&mut *b, IterObj::Busy),
                    Err(_) => return Err(Trap::internal("iterator is already in use")),
                };
                if let IterObj::Busy = obj {
                    return Err(Trap::internal("iterator is already in use"));
                }
                let r = self.iter_next(&mut obj);
                *rc.borrow_mut() = obj;
                r
            }
            Value::Ref(p) => {
                let v = self.load_place(p)?;
                self.iter_next_value(&v)
            }
            v => Err(type_err("iterator", v)),
        }
    }
}

fn index_vec(v: &[Value], idx: usize) -> VResult<Value> {
    check_index(v.len(), idx)?;
    Ok(v[idx].clone())
}

fn check_index(len: usize, idx: usize) -> VResult<()> {
    if idx >= len {
        return Err(Trap::panic(format!("index out of bounds: the len is {} but the index is {}", len, idx)));
    }
    Ok(())
}

fn dangling() -> Trap {
    Trap::panic("dangling reference")
}

/// The value at the end of a path without references inside it.
fn read_path(mut cur: &Value, path: &[PathElem]) -> VResult<Value> {
    for el in path {
        if let (Value::Vec(h), PathElem::Slice(lo, hi)) = (cur, el) {
            return Ok(Value::vec(h.v.get(*lo..*hi).ok_or_else(dangling)?.to_vec()));
        }
        cur = step(cur, el).ok_or_else(dangling)?;
    }
    Ok(cur.clone())
}

/// Change the value at the end of a path. A slice is lent as a vector of its
/// own: its elements move out, `f` works on them and they move back. (`f` may
/// also take that vector and put it back in a second call, see `CallSwap`.)
fn write_path<R>(mut cur: &mut Value, path: &[PathElem], f: impl FnOnce(&mut Value) -> VResult<R>) -> VResult<R> {
    for el in path {
        if let PathElem::Slice(lo, hi) = el {
            let Value::Vec(h) = cur else { return Err(dangling()) };
            let window = Rc::make_mut(h).v.get_mut(*lo..*hi).ok_or_else(dangling)?;
            let mut part = Value::vec(window.iter_mut().map(std::mem::take).collect());
            let result = f(&mut part);
            if let Value::Vec(h) = &mut part {
                for (slot, v) in window.iter_mut().zip(&mut Rc::make_mut(h).v) {
                    *slot = std::mem::take(v);
                }
            }
            return result;
        }
        cur = step_mut(cur, el).ok_or_else(dangling)?;
    }
    f(cur)
}

/// Does a value (shallowly) contain something whose drop is observable?
pub fn holds_owner(v: &Value) -> bool {
    match v {
        Value::Rc(_) | Value::Cell(_) | Value::Weak(_) => true,
        Value::Enum(SENDER_TAG, _) => true,
        Value::Closure(c) => c.owns,
        Value::Tuple(h) | Value::Vec(h) | Value::Enum(_, h) => h.v.iter().any(holds_owner),
        Value::Map(m) => m.iter().any(|(k, x)| holds_owner(k) || holds_owner(x)),
        Value::BMap(m) => m.iter().any(|(k, x)| holds_owner(k) || holds_owner(x)),
        _ => false,
    }
}

pub fn partial_cmp_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::Tuple(x), Value::Tuple(y)) | (Value::Vec(x), Value::Vec(y)) => {
            for (p, q) in x.v.iter().zip(y.v.iter()) {
                match partial_cmp_values(p, q) {
                    Some(std::cmp::Ordering::Equal) => continue,
                    other => return other,
                }
            }
            Some(x.v.len().cmp(&y.v.len()))
        }
        _ => Some(a.cmp(b)),
    }
}

fn step<'a>(v: &'a Value, el: &PathElem) -> Option<&'a Value> {
    match (v, el) {
        (Value::Tuple(h) | Value::Enum(_, h), PathElem::Field(i)) => h.v.get(*i as usize),
        (Value::Vec(h), PathElem::Index(i)) => h.v.get(*i),
        (Value::Map(m), PathElem::Key(k)) => m.get(k),
        (Value::Map(m), PathElem::Index(i)) => m.entries.get(*i)?.as_ref().map(|e| &e.1),
        (Value::BMap(m), PathElem::Key(k)) => m.get(k),
        _ => None,
    }
}

fn step_mut<'a>(v: &'a mut Value, el: &PathElem) -> Option<&'a mut Value> {
    match (v, el) {
        (Value::Tuple(h) | Value::Enum(_, h), PathElem::Field(i)) => Rc::make_mut(h).v.get_mut(*i as usize),
        (Value::Vec(h), PathElem::Index(i)) => Rc::make_mut(h).v.get_mut(*i),
        (Value::Map(m), PathElem::Key(k)) => Rc::make_mut(m).get_mut(k),
        (Value::Map(m), PathElem::Index(i)) => Rc::make_mut(m).entries.get_mut(*i)?.as_mut().map(|e| &mut e.1),
        (Value::BMap(m), PathElem::Key(k)) => Rc::make_mut(m).get_mut(k),
        _ => None,
    }
}

pub fn cast(from: Prim, to: Prim, v: &Value) -> VResult<Value> {
    let int_ty = |p: Prim| IntTy::from_code(p as u32);
    Ok(match (from, v) {
        (0..=9, Value::Int(x)) => {
            let w = widen(int_ty(from), *x);
            match to {
                0..=9 => Value::Int(wrap(int_ty(to), w)),
                P_F32 => Value::Float(w as f64 as f32 as f64),
                P_F64 => Value::Float(w as f64),
                P_CHAR => Value::Char(char::from(*x as u8)),
                _ => return Err(Trap::internal("bad cast")),
            }
        }
        (P_F32 | P_F64, Value::Float(f)) => match to {
            0..=9 => Value::Int(float_to_int(int_ty(to), *f)),
            P_F32 => Value::Float(*f as f32 as f64),
            P_F64 => Value::Float(*f),
            _ => return Err(Trap::internal("bad cast")),
        },
        (P_CHAR, Value::Char(c)) => match to {
            0..=9 => Value::Int(wrap(int_ty(to), *c as u32 as i128)),
            P_CHAR => Value::Char(*c),
            _ => return Err(Trap::internal("bad cast")),
        },
        (P_BOOL, Value::Bool(b)) => match to {
            0..=9 => Value::Int(*b as i64),
            P_BOOL => Value::Bool(*b),
            _ => return Err(Trap::internal("bad cast")),
        },
        _ => return Err(type_err("primitive", v)),
    })
}
