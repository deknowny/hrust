//! Embedding: run hrust programs inside a host application.
//!
//! An [`Engine`] holds everything a host decides about the programs it runs:
//! the permissions (the `--allow-*` flags of the CLI, all denied by default),
//! the limits (fuel, memory, wall time) and the host functions the programs
//! may call. It compiles sources into [`Script`]s and runs them with their
//! output captured; one engine compiles and runs any number of scripts.
//!
//! ```
//! use hrust::engine::{Engine, HostType, HostValue};
//!
//! let mut engine = Engine::new();
//! engine.fuel(1_000_000).register_fn("host::greeting", &[HostType::Str], HostType::Str, |args| match &args[0] {
//!     HostValue::Str(name) => Ok(HostValue::Str(format!("hello, {}", name))),
//!     _ => Err("expected a string".to_string()),
//! });
//! let script = engine.compile("fn main() { println!(\"{}\", host::greeting(\"world\").unwrap()); }", "main.hrs").unwrap();
//! let out = engine.run(&script, &[]);
//! assert_eq!(out.code, 0);
//! assert_eq!(String::from_utf8_lossy(&out.stdout), "hello, world\n");
//! ```
//!
//! A host function is called from the program by its full path,
//! `module::name(args)`; its result is always `Result<T, String>`: the `Err`
//! of the host function is an ordinary value the program handles (`?`,
//! `match`, `unwrap` panics as usual). See `docs/embedding.md`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::async_host::{self, AsyncBody};
use crate::bytecode::Program;
pub use crate::cpu::CpuPool;
use crate::diag::{Diag, Pos};
use crate::perms::Permissions;
use crate::types::{FloatTy, IntTy, Ty};
use crate::value::Value;
pub use crate::vm::TlsConnector;
use crate::vm::{Args, Limits, Trap, TrapKind, VResult, Vm};
pub use crate::{Exit, Outcome, EXIT_FUEL, EXIT_INTERRUPTED, EXIT_MEMORY, EXIT_PANIC, EXIT_SNAPSHOT, EXIT_TIMEOUT};

/// The type of a host function's parameter or result, as the program sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostType {
    /// `()`
    Unit,
    /// `bool`
    Bool,
    /// `i64`
    Int,
    /// `f64`
    Float,
    /// `&str` as a parameter, `String` as a result
    Str,
    /// `Vec<u8>`
    Bytes,
    /// `Vec<String>`
    Strs,
}

impl HostType {
    /// The checker's type of a parameter (`param`) or of the `Ok` value.
    fn ty(self, param: bool) -> Ty {
        match self {
            HostType::Unit => Ty::unit(),
            HostType::Bool => Ty::Bool,
            HostType::Int => Ty::Int(IntTy::I64),
            HostType::Float => Ty::Float(FloatTy::F64),
            HostType::Str if param => Ty::Str,
            HostType::Str => Ty::string(),
            HostType::Bytes => Ty::vec(Ty::Int(IntTy::U8)),
            HostType::Strs => Ty::vec(Ty::string()),
        }
    }
}

/// A value passed to or returned by a host function.
#[derive(Clone, Debug, PartialEq)]
pub enum HostValue {
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    Strs(Vec<String>),
}

impl HostValue {
    /// The type of this value.
    pub fn ty(&self) -> HostType {
        match self {
            HostValue::Unit => HostType::Unit,
            HostValue::Bool(_) => HostType::Bool,
            HostValue::Int(_) => HostType::Int,
            HostValue::Float(_) => HostType::Float,
            HostValue::Str(_) => HostType::Str,
            HostValue::Bytes(_) => HostType::Bytes,
            HostValue::Strs(_) => HostType::Strs,
        }
    }
}

/// The body of a host function: the arguments (of the declared types, in
/// order) to the `Ok` value (of the declared result type) or an error message.
pub type HostFnBody = dyn Fn(&[HostValue]) -> Result<HostValue, String> + Send + Sync;

#[derive(Clone)]
enum FunctionBody {
    Sync(Arc<HostFnBody>),
    Async(Arc<AsyncBody>),
}

/// A function the host gives to the programs ([`Engine::register_fn`]).
#[derive(Clone)]
pub struct HostFn {
    /// `module::name`, the path the program calls
    pub path: String,
    pub params: Vec<HostType>,
    pub ret: HostType,
    body: FunctionBody,
}

impl std::fmt::Debug for HostFn {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("HostFn").field("path", &self.path).field("params", &self.params).field("ret", &self.ret).finish()
    }
}

/// Signatures of the host functions for the checker: (path, parameters, result).
pub(crate) fn signatures(fns: &[HostFn]) -> Vec<(String, Vec<Ty>, Ty)> {
    fns.iter().map(|f| (f.path.clone(), f.params.iter().map(|p| p.ty(true)).collect(), Ty::result(f.ret.ty(false), Ty::string()))).collect()
}

/// Modules of std a program names without `std::` (`env::var`, `mem::swap`).
const STD_MODULES: &str = "alloc any cell char cmp collections convert env f32 f64 fmt fs hash i8 i16 i32 i64 io isize iter mem net num \
                           ops option path prelude process ptr rc result slice str string sync thread time u8 u16 u32 u64 usize vec";

/// Names a host module cannot take: std's, the language's and the batteries'.
fn reserved(module: &str) -> bool {
    matches!(module, "std" | "core" | "crate" | "self" | "super" | "hrust_rt")
        || STD_MODULES.split_whitespace().any(|m| m == module)
        || crate::batteries::BATTERIES.iter().any(|b| b.0 == module)
}

fn ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c == '_' || c.is_ascii_alphabetic()) && cs.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// The native behind every host function call (`host.call:INDEX`).
pub(crate) fn host_call(vm: &mut Vm, a: Args, x: u32) -> VResult<Value> {
    let f = match vm.host.fns.get(x as usize) {
        Some(f) => f.clone(),
        None => return Err(Trap { kind: TrapKind::Internal(format!("no host function #{}", x)), pos: None }),
    };
    let result = if let Some(reply) = async_host::reply(vm) {
        reply?
    } else {
        let mut args = Vec::with_capacity(f.params.len());
        for (i, t) in f.params.iter().enumerate() {
            args.push(to_host(&vm.arg(a, i)?, *t)?);
        }
        // A host call is not free: it counts like a small loop.
        vm.charge(100)?;
        match &f.body {
            FunctionBody::Sync(body) => body(&args),
            FunctionBody::Async(body) => {
                let body = body.clone();
                async_host::invoke(vm, move || body(args))?
            }
        }
    };
    match result {
        Ok(v) if v.ty() == f.ret => Ok(Value::ok(from_host(v))),
        Ok(v) => Err(Trap {
            kind: TrapKind::Panic(format!("host function `{}` returned {:?}, declared {:?}", f.path, v.ty(), f.ret)),
            pos: None,
        }),
        Err(e) => Ok(Value::err(Value::str(e))),
    }
}

fn bad(t: HostType, v: &Value) -> Trap {
    Trap { kind: TrapKind::Internal(format!("host call: expected {:?}, found {}", t, v.kind())), pos: None }
}

fn to_host(v: &Value, t: HostType) -> VResult<HostValue> {
    let s = |v: &Value| match v {
        Value::Str(h) => Ok(h.s.clone()),
        v => Err(bad(t, v)),
    };
    Ok(match (t, v) {
        (HostType::Unit, _) => HostValue::Unit,
        (HostType::Bool, Value::Bool(b)) => HostValue::Bool(*b),
        (HostType::Int, Value::Int(i)) => HostValue::Int(*i),
        (HostType::Float, Value::Float(f)) => HostValue::Float(*f),
        (HostType::Str, v) => HostValue::Str(s(v)?),
        (HostType::Bytes, Value::Vec(h)) => {
            HostValue::Bytes(h.v.iter().map(|x| if let Value::Int(i) = x { Ok(*i as u8) } else { Err(bad(t, x)) }).collect::<VResult<_>>()?)
        }
        (HostType::Strs, Value::Vec(h)) => HostValue::Strs(h.v.iter().map(s).collect::<VResult<_>>()?),
        (t, v) => return Err(bad(t, v)),
    })
}

fn from_host(v: HostValue) -> Value {
    match v {
        HostValue::Unit => Value::Unit,
        HostValue::Bool(b) => Value::Bool(b),
        HostValue::Int(i) => Value::Int(i),
        HostValue::Float(f) => Value::Float(f),
        HostValue::Str(s) => Value::str(s),
        HostValue::Bytes(b) => Value::vec(b.into_iter().map(|x| Value::Int(x as i64)).collect()),
        HostValue::Strs(v) => Value::vec(v.into_iter().map(Value::str).collect()),
    }
}

/// A compiled program, ready to run any number of times ([`Engine::run`]).
pub struct Script {
    prog: Arc<Program>,
    name: String,
}

impl Script {
    /// The file name the script was compiled under (errors and panics name it).
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The action to take at a VM interrupt checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    Continue,
    Stop,
}

/// Compiles and runs hrust programs for a host application: permissions,
/// limits and host functions in one place. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct Engine {
    limits: Limits,
    compile_timeout: Option<Duration>,
    async_settings: async_host::Settings,
}

/// Default limit of one compilation ([`Engine::compile_timeout`]).
pub const DEFAULT_COMPILE_TIMEOUT: Duration = Duration::from_secs(10);

impl Default for Engine {
    fn default() -> Engine {
        Engine::new()
    }
}

impl Engine {
    /// Everything denied, 10⁹ fuel steps, 256 MiB, no wall-time limit for
    /// runs, 10 s for a compilation, no host functions.
    pub fn new() -> Engine {
        Engine {
            limits: Limits::default(),
            compile_timeout: Some(DEFAULT_COMPILE_TIMEOUT),
            async_settings: async_host::Settings::default(),
        }
    }

    /// The permissions of the programs: [`Permissions::default`] denies
    /// everything; [`Permissions::parse_flag`] takes the CLI's `--allow-*` flags.
    pub fn permissions(&mut self, perms: Permissions) -> &mut Engine {
        self.limits.perms = perms;
        self
    }

    /// Resolve relative script filesystem paths and child working directories
    /// from this directory. Child processes start with the supplied environment.
    /// This does not grant filesystem or command access.
    pub fn process_context(&mut self, directory: std::path::PathBuf, env: Vec<(String, String)>) -> &mut Engine {
        self.limits.host.process_context = Some(crate::vm::ProcessContext { directory, env });
        self
    }

    /// Expose a host-maintained POSIX signal number to the running script.
    /// The script can poll it while supervising children and clean up before exit.
    pub fn signal_flag(&mut self, signal: Arc<std::sync::atomic::AtomicUsize>) -> &mut Engine {
        self.limits.host.signal_flag = Some(signal);
        self
    }

    /// Fuel: the number of steps a run may take (exit code [`crate::EXIT_FUEL`]).
    pub fn fuel(&mut self, steps: u64) -> &mut Engine {
        self.limits.fuel = steps;
        self
    }

    /// Memory limit in bytes (exit code [`crate::EXIT_MEMORY`]).
    pub fn memory(&mut self, bytes: u64) -> &mut Engine {
        self.limits.mem = bytes;
        self
    }

    /// Wall-time limit of one compilation (default 10 s; `None`: none). A
    /// source that takes longer is rejected with H030, so an untrusted source
    /// cannot hold the host's thread.
    pub fn compile_timeout(&mut self, limit: Option<Duration>) -> &mut Engine {
        self.compile_timeout = limit;
        self
    }

    /// Wall-time limit of one run (exit code [`crate::EXIT_TIMEOUT`]). It is
    /// checked at loop headers and function entries, so a program waiting
    /// inside one call (a host function, a process, a socket read) is stopped
    /// only when that call returns.
    pub fn timeout(&mut self, limit: Duration) -> &mut Engine {
        self.limits.timeout = Some(limit);
        self
    }

    /// Check a host interrupt at startup and periodically at fuel checkpoints.
    /// `Stop` ends the run with [`Exit::Interrupted`]. Applies to both run modes.
    pub fn set_interrupt(&mut self, hook: impl Fn() -> Interrupt + Send + Sync + 'static) -> &mut Engine {
        self.limits.host.interrupt = Some(Arc::new(hook));
        self
    }

    /// Remove the interrupt hook installed by [`Engine::set_interrupt`].
    pub fn clear_interrupt(&mut self) -> &mut Engine {
        self.limits.host.interrupt = None;
        self
    }

    /// Use a host-supplied timer for `std::thread::sleep` in async runs.
    /// It is created and polled on the executor that drives [`Engine::run_async`].
    /// The VM uses its own real timer by default. With `tokio-timer`, it
    /// uses `tokio::time::sleep` when polled inside a Tokio runtime.
    pub fn async_sleep<F, Fut>(&mut self, timer: F) -> &mut Engine
    where
        F: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.async_settings.timer = Some(Arc::new(move |duration| Box::pin(timer(duration))));
        self
    }

    /// Advance the virtual clock immediately in async runs, as in [`Engine::run`].
    pub fn virtual_async_sleep(&mut self, enabled: bool) -> &mut Engine {
        self.async_settings.virtual_sleep = enabled;
        self
    }

    /// Compute only while `pool` has a free turn, in [`Engine::run_async`].
    /// Scripts that sleep, await a host function or block in the operating
    /// system hold no turn. Waiting for a turn counts towards
    /// [`Engine::timeout`] and spends no fuel. [`Engine::run`] ignores the pool.
    pub fn cpu_pool(&mut self, pool: &CpuPool) -> &mut Engine {
        self.async_settings.pool = Some(pool.clone());
        self
    }

    /// The TLS client behind `https://` of the `ureq` battery (none: an
    /// `io::Error` of kind `Unsupported`).
    pub fn tls(&mut self, connector: Arc<dyn TlsConnector>) -> &mut Engine {
        self.limits.host.tls = Some(connector);
        self
    }

    /// Give the programs a function: `path` is `module::name`, called as
    /// `module::name(args)` from any module of the program, with arguments of
    /// the types `params` and the result `Result<ret, String>` (`Err` is the
    /// body's error). Registering a path again replaces the function.
    ///
    /// # Panics
    ///
    /// If `path` is not two identifiers joined by `::` with a lowercase module
    /// name, or the module is a name of std or of a battery (`std`, `env`,
    /// `fs`, `serde_json`, ...).
    pub fn register_fn<F>(&mut self, path: &str, params: &[HostType], ret: HostType, body: F) -> &mut Engine
    where
        F: Fn(&[HostValue]) -> Result<HostValue, String> + Send + Sync + 'static,
    {
        self.add_function(path, params, ret, FunctionBody::Sync(Arc::new(body)))
    }

    /// Register a host function that runs on the executor polling
    /// [`Engine::run_async`]. It receives owned arguments and its result is
    /// `Result<ret, String>` in the script. Paths follow [`Engine::register_fn`].
    pub fn async_fn<F, Fut>(&mut self, path: &str, params: &[HostType], ret: HostType, body: F) -> &mut Engine
    where
        F: Fn(Vec<HostValue>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<HostValue, String>> + Send + 'static,
    {
        self.add_function(path, params, ret, FunctionBody::Async(Arc::new(move |args| Box::pin(body(args)))))
    }

    fn add_function(&mut self, path: &str, params: &[HostType], ret: HostType, body: FunctionBody) -> &mut Engine {
        let (module, name) = match path.split_once("::") {
            Some((m, n)) if ident(m) && ident(n) && m.starts_with(|c: char| c.is_ascii_lowercase()) => (m, n),
            _ => panic!("host function path `{}` is not `module::name`", path),
        };
        if reserved(module) {
            panic!("host module name `{}` is reserved (std or a battery)", module);
        }
        let f = HostFn { path: format!("{}::{}", module, name), params: params.to_vec(), ret, body };
        match self.limits.host.fns.iter_mut().find(|x| x.path == f.path) {
            Some(x) => *x = f,
            None => self.limits.host.fns.push(f),
        }
        self
    }

    /// The host functions registered so far.
    pub fn host_fns(&self) -> &[HostFn] {
        &self.limits.host.fns
    }

    /// The limits a run gets (permissions, fuel, memory, wall time, host).
    #[doc(hidden)]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Check and compile a single-file program held in memory; `name` is the
    /// file name used in errors and panics. `mod name;` is an error here (no
    /// files are read); inline modules and the batteries work.
    pub fn compile(&self, src: &str, name: &str) -> Result<Script, Diag> {
        self.compile_with(src, name, &|_| None)
    }

    /// Check and compile the program in the file `path`, with its module
    /// files (`mod name;` loads `name.hrs` next to the declaring file).
    pub fn compile_file(&self, path: &str) -> Result<Script, Diag> {
        let src = std::fs::read_to_string(path).map_err(|e| Diag::new("H002", format!("cannot read {}: {}", path, e), Pos::default()))?;
        self.compile_with(&src, path, &crate::read_fs)
    }

    /// [`Engine::compile`] reading module files through `read`.
    pub fn compile_with(&self, src: &str, name: &str, read: &crate::SourceReader) -> Result<Script, Diag> {
        // a bug in hrust is an error of this compilation, not a panic of the host
        let compiled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::budget::with(self.compile_timeout, || {
                let ck = crate::check_with_reader(src, name, &self.limits.perms, &self.limits.host, read)?;
                crate::compile_checked(&ck, name)
            })
        }));
        match compiled {
            Ok(prog) => Ok(Script { prog: Arc::new(prog?), name: name.to_string() }),
            Err(panic) => Err(Diag::new("H900", format!("internal compiler error: {}", panic_message(&panic)), Pos::default())),
        }
    }

    /// Run a script with its output captured: `env::args()` is the script's
    /// name, then `args`. The outcome holds stdout, stderr, the exit code
    /// (the program's own, 101 on panic, [`crate::EXIT_FUEL`],
    /// [`crate::EXIT_MEMORY`], [`crate::EXIT_TIMEOUT`]) and the fuel used.
    pub fn run(&self, script: &Script, args: &[&str]) -> Outcome {
        let limits = self.run_limits(script, args);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::run_program(&script.prog, &limits, true)))
            .unwrap_or_else(|panic| vm_panic(panic_message(&panic)))
    }

    /// Run a script on a worker and drive its host futures on the calling
    /// executor. Dropping the returned future drops pending host calls and
    /// tells the worker to stop at the next checkpoint. Blocking synchronous
    /// calls must return before the worker can stop.
    pub fn run_async(&self, script: &Script, args: &[&str]) -> impl Future<Output = Outcome> + Send + 'static {
        async_host::run(script.prog.clone(), self.run_limits(script, args), self.async_settings.clone())
    }

    fn run_limits(&self, script: &Script, args: &[&str]) -> Limits {
        let mut limits = self.limits.clone();
        limits.perms.args = std::iter::once(script.name.clone()).chain(args.iter().map(|s| s.to_string())).collect();
        limits
    }

    /// Compile and run in one step.
    pub fn eval(&self, src: &str, name: &str, args: &[&str]) -> Result<Outcome, Diag> {
        let script = self.compile(src, name)?;
        Ok(self.run(&script, args))
    }
}

pub(crate) fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    match panic.downcast_ref::<&str>() {
        Some(s) => s.to_string(),
        None => panic.downcast_ref::<String>().cloned().unwrap_or_else(|| "panic".to_string()),
    }
}

pub(crate) fn vm_panic(message: String) -> Outcome {
    Outcome {
        stdout: vec![],
        stderr: format!("error[H900]: internal VM error: {message}\n"),
        exit: Exit::Panic,
        code: crate::EXIT_PANIC,
        snapshot: None,
        fuel_used: 0,
    }
}
