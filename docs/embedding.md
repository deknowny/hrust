# Embedding hrust

`hrust` runs `.hrs` programs inside a host application. Its default build has no
external dependencies and provides a real timer for async sleeps. The optional
`tokio-timer` feature uses Tokio timers when the executor is Tokio. Everything the host decides about the programs lives in one
value, `hrust::engine::Engine`:

- **permissions** — the CLI's `--allow-*` flags as `hrust::perms::Permissions`,
  all denied by default;
- **limits** — fuel (steps), memory (bytes), wall time;
- **host functions** — Rust closures the programs call as `module::name(..)`;
- **TLS** — the client behind `https://` of the `ureq` battery, if any.

An engine compiles sources into `Script`s and runs them with stdout and stderr
captured. It is `Send + Sync`, immutable while it compiles and runs, and can
be reused for any number of scripts and runs: every run starts with the full
fuel, a fresh heap and a fresh virtual clock.

## API

```rust
use hrust::engine::{Engine, HostFn, HostType, HostValue, Script};

impl Engine {
    pub fn new() -> Engine;                                        // all denied, 10^9 fuel, 256 MiB, no run time limit, 10 s to compile
    pub fn permissions(&mut self, perms: Permissions) -> &mut Engine;
    pub fn compile_timeout(&mut self, limit: Option<Duration>) -> &mut Engine; // H030 past it
    pub fn process_context(&mut self, dir: PathBuf, env: Vec<(String, String)>) -> &mut Engine;
    pub fn fuel(&mut self, steps: u64) -> &mut Engine;               // u64::MAX = unlimited
    pub fn memory(&mut self, bytes: u64) -> &mut Engine;
    pub fn timeout(&mut self, limit: Duration) -> &mut Engine;
    pub fn cpu_pool(&mut self, pool: &CpuPool) -> &mut Engine;       // run_async: how many scripts compute at once
    pub fn tls(&mut self, connector: Arc<dyn TlsConnector>) -> &mut Engine;
    pub fn register_fn<F>(&mut self, path: &str, params: &[HostType], ret: HostType, body: F) -> &mut Engine
    where
        F: Fn(&[HostValue]) -> Result<HostValue, String> + Send + Sync + 'static;
    pub fn host_fns(&self) -> &[HostFn];

    pub fn compile(&self, src: &str, name: &str) -> Result<Script, Diag>;          // one file, nothing read from disk
    pub fn compile_file(&self, path: &str) -> Result<Script, Diag>;                // with `mod name;` files
    pub fn compile_with(&self, src: &str, name: &str, read: &SourceReader) -> Result<Script, Diag>;
    pub fn run(&self, script: &Script, args: &[&str]) -> Outcome;                  // output captured
    pub fn run_async(&self, script: &Script, args: &[&str]) -> impl Future<Output = Outcome> + Send + 'static;
    pub fn eval(&self, src: &str, name: &str, args: &[&str]) -> Result<Outcome, Diag>;
}

pub enum HostType { Unit, Bool, Int, Float, Str, Bytes, Strs }
pub enum HostValue { Unit, Bool(bool), Int(i64), Float(f64), Str(String), Bytes(Vec<u8>), Strs(Vec<String>) }

pub struct Outcome { pub stdout: Vec<u8>, pub stderr: String, pub exit: Exit, pub code: i32, pub snapshot: Option<Vec<u8>>, pub fuel_used: u64 }
pub enum Exit { Code(i32), Panic, OutOfFuel, OutOfMemory, Snapshot, Timeout, Interrupted }   // #[non_exhaustive]

// permissions: everything denied, then what the scripts may do
let perms = Permissions::new().allow_read("data").allow_write("out").allow_run("git").allow_env("HOME");
let perms = Permissions::from_flags(["--allow-read=data", "--allow-net=api.example.com"])?;
```

`Outcome::exit` says why the run ended; `Outcome::code` is its exit code: the program's own (`0`, `process::exit(n)`),
`1` for `main` returning `Err`, `101` on panic, `102` fuel exhausted
(`EXIT_FUEL`), `103` memory limit (`EXIT_MEMORY`), `105` wall-time limit
(`EXIT_TIMEOUT`), or `106` when the interrupt hook returns `Stop` (`EXIT_INTERRUPTED`).
The reason is also the last line of `stderr`. Script panics and handled internal
errors (H900) end the run with an outcome.

### Host functions

```rust
engine.register_fn("host::fetch", &[HostType::Str], HostType::Str, |args| match &args[0] {
    HostValue::Str(url) => my_fetch(url).map(HostValue::Str).map_err(|e| e.to_string()),
    _ => unreachable!("the checker guarantees the types"),
});
```

The program calls it by its full path, from any module:

```rust
fn main() {
    match host::fetch("https://example.org/") {
        Ok(body) => println!("{} bytes", body.len()),
        Err(e) => eprintln!("refused: {}", e),
    }
}
```

| `HostType` | parameter in the program | result in the program |
|---|---|---|
| `Unit` | `()` | `Result<(), String>` |
| `Bool` | `bool` | `Result<bool, String>` |
| `Int` | `i64` | `Result<i64, String>` |
| `Float` | `f64` | `Result<f64, String>` |
| `Str` | `&str` | `Result<String, String>` |
| `Bytes` | `Vec<u8>` | `Result<Vec<u8>, String>` |
| `Strs` | `Vec<String>` | `Result<Vec<String>, String>` |

- Calls are type-checked like any call: a wrong argument count or type, or an
  unregistered `module::name`, is a compile error (`check`), not a run-time one.
- The result is always `Result<T, String>`; the `Err` of the closure is an
  ordinary value the program handles (`?`, `match`); `unwrap` on it panics
  with Rust's message.
- A closure that returns a value of another type than declared ends the run
  with a panic naming the function (a host bug, not the program's).
- A call costs 100 fuel steps; the time spent inside the closure is the
  host's: the wall-time limit is checked at loop headers and function
  entries, so a closure that blocks is stopped only when it returns. Give
  blocking host functions their own timeouts.
- `module` is a lowercase identifier that is not a std module (`std`, `env`,
  `fs`, `process`, ...) or a battery (`serde_json`, `regex`, `humantime`,
  `ureq`); `register_fn` panics otherwise. Registering a path again replaces
  the function. Group functions by module (`ci::run`, `ci::read`, `kv::get`).
- Closures are `Send + Sync` and may hold state (`Arc<Mutex<..>>`). In `run`,
  synchronous host functions run on the calling thread. In `run_async`, they
  run on that script's VM worker.

### Async host functions

`Engine::async_fn(path, params, ret, |args| async move { … })` receives a
`Vec<HostValue>` and returns a `Send` future with output `Result<HostValue, String>`.
A script calls it as `module::name(args)` and handles `Result<T, String>` just as
for `register_fn`. Calling an async host function with `run` returns an error to
the script. [Tokio example](../README.md#embedding-with-an-async-host)

`Engine::run_async` owns a worker thread per run so VM stacks and callbacks can
stay parked. The executor polling the returned `Send` future also polls its async
host functions. You can `.await` several runs together or pass them to
`tokio::spawn`. Keep code inside these host futures nonblocking for the executor.

`std::thread::sleep` in `run_async` parks the calling fiber until a real timer
expires. The VM worker uses a timed wait by default. With `tokio-timer` and a
Tokio runtime with time enabled, the executor polls `tokio::time::sleep`.
`Engine::async_sleep` overrides the built-in timer with a closure from `Duration`
to a `Send` future returning `()`. Use
`Engine::virtual_async_sleep(true)` to advance the logical clock without a real
wait. `run` keeps virtual sleep. Waiting itself uses no fuel. Reading the real
clock from a script still requires `--allow-time`.

`Engine::timeout` includes waits for sleep timers and async calls. Dropping the
run future drops pending host futures and requests that the worker stop at its
next checkpoint. `Engine::set_interrupt(|| Interrupt::Continue)` installs a
checkpoint hook for either run mode. Return `Interrupt::Stop` to end the run with
`Exit::Interrupted`. The hook also runs at startup.

An empty script channel can park while another fiber awaits host input and sends
the result. For host input, register an async function that receives from your
own channel. `stdin`, sockets and synchronous host functions still perform
blocking I/O on the VM worker. Such a call must return before the worker can
stop. `.hsnap` snapshots are available through the synchronous runner. Async
runs do not serialize live host futures or timer waits.

### Limiting CPU use

By default every async run computes as soon as it can, so many busy scripts can
use every core. A `CpuPool` sets a ceiling. Clones share it, so one pool can
cover several engines:

```rust
use hrust::engine::{CpuPool, Engine};

let pool = CpuPool::new(2).quantum(200_000); // two scripts compute at once
let mut engine = Engine::new();
engine.cpu_pool(&pool);
```

- A script that has used its quantum of fuel steps (1 000 000 by default) lets
  the next one in the queue compute. An endless loop slows the others down but
  does not stop them.
- A script holds no turn while it sleeps, awaits an `async_fn`, waits for a
  child process, or blocks on a socket or stdin. Its variables and call stack
  stay in place, also inside a callback such as `iter.map(..)`.
- A synchronous host function runs during the script's turn. Use `async_fn` for
  calls that wait.
- The queue is first come, first served across all runs. It has no priorities
  or per-user shares. `Outcome::fuel_used` is there for your own accounting.
- Queueing counts towards `Engine::timeout` and spends no fuel. Dropping the
  run's future removes it from the queue.

The turn passes at the same checkpoints as the other limits, so one long
built-in call, such as sorting a large vector, can overrun its quantum. Each
run still has its own worker thread. Limit the number of runs in the host if
you expect thousands. `Engine::run` ignores the pool.

### Permissions

`Permissions::default()` denies everything; `parse_flag` takes the CLI's
flags (`--allow-read=PATH`, `--allow-write=PATH`, `--allow-net=HOST`, `--allow-run=PROG`,
`--allow-env`, `--allow-time`, `--epoch=SECS`). A program that names a denied
capability (`std::fs`, `std::net`, `std::process`, `env::var`, `ureq`) does
not compile (H013); with a grant, every path, host and program is checked on
each call and a violation is an `io::Error` of kind `PermissionDenied`.
Without `--allow-time` the clock is virtual: `Instant`/`SystemTime` start at
`--epoch` and move only with `thread::sleep`, which does not wait. Threads
are deterministic fibers. With nothing granted, a run is a pure function of
the source, the arguments and the host functions' answers.

### Limits

| limit | setter | default | exit code |
|---|---|---|---|
| fuel (steps; loops, calls, natives per element) | `fuel` | 10⁹ | 102 |
| memory (heap bytes the program holds) | `memory` | 256 MiB | 103 |
| wall time of one run | `timeout` | none | 105 |
| call depth | — | 20 000 frames | 101 |

Compile and call `Engine::run` on a thread with a large stack: at least 64 MiB
(`std::thread::Builder::new().stack_size(64 << 20)`). The VM itself does not recurse
deeply, but natives that walk deep values (formatting, comparison) do, and
the compiler recurses over the syntax tree. The tree is bounded: deeper than
`hrust::parser::MAX_NESTING` (512) levels of nested expressions, operator or
method chains, blocks, types or patterns, or delimiters, a program is
rejected with H010 instead of overflowing the host's stack.

Compilation has its own wall-time budget, 10 seconds by default. Change it with
`Engine::compile_timeout`. Limit the size of untrusted sources before compiling.

## Example: a CI runner host

A trusted repository's checks written as hrust scripts: the host gives them
a restricted way to run tools and read the repository, captures output and
status, and enforces a time limit per check. The scripts are trusted
(reviewed code), so the limits protect against mistakes — a hung tool, an
endless loop — not against an attacker.

```rust
use hrust::engine::{Engine, HostType, HostValue};
use hrust::perms::Permissions;
use std::time::Duration;

fn ci_engine(repo: &str) -> Engine {
    let mut perms = Permissions::default();
    perms.parse_flag(&format!("--allow-fs={}", repo)).unwrap();  // std::fs, only inside the checkout
    perms.parse_flag("--allow-env").unwrap();
    perms.parse_flag("--allow-time").unwrap();                    // real clock for durations in reports
    let mut e = Engine::new();
    e.permissions(perms).fuel(u64::MAX).memory(1 << 30).timeout(Duration::from_secs(30 * 60));
    // run an allow-listed tool with its own timeout: [program, args...] -> combined output, or an error with the status
    e.register_fn("ci::run", &[HostType::Strs, HostType::Int], HostType::Str, |a| match (&a[0], &a[1]) {
        (HostValue::Strs(argv), HostValue::Int(secs)) => run_tool(argv, *secs as u64).map(HostValue::Str),
        _ => unreachable!(),
    });
    e.register_fn("ci::status", &[HostType::Str, HostType::Str], HostType::Unit, |a| {
        // record a step's status ("ok" / "fail" / "skip") and a message for the report
        Ok(HostValue::Unit)
    });
    e
}

fn run_check(e: &Engine, path: &str) -> hrust::Outcome {
    let script = e.compile_file(path).expect("check compiles");  // compile errors are reported before anything runs
    e.run(&script, &[])
}
```

Choices behind it:

- `--allow-run` stays off: tools run only through `ci::run`, which the host
  implements with an allow-list, a per-call timeout (`timeout` stops the
  script between calls; the tool's own deadline stops the tool) and its
  output size cap. `std::process` remains available for hosts that prefer it
  (`--allow-run=cargo,git`), but then the per-call timeout is the tool's.
- Files through `std::fs` limited to the checkout (`--allow-fs=REPO`); a path
  outside is a `PermissionDenied` error the script reports.
- `fuel(u64::MAX)` and a wall-time limit: checks are long and trusted, so
  time, not steps, is the budget.
- Output: `Outcome::stdout`/`stderr` is the log of the check, `code` its
  status; `compile_file` errors (`Diag::render`) point at the script's line.

## Example: an untrusted user scripts host

Small scripts written by end users of a service, run on the service's
servers on their behalf: strict sandbox, nothing but the functions the host
offers, the same answer every time.

```rust
use hrust::engine::{Engine, HostType, HostValue};
use std::time::Duration;

fn user_engine(account: AccountHandle) -> Engine {
    let mut e = Engine::new();                 // Permissions::default(): no fs, no net, no processes, no env, virtual clock
    e.fuel(5_000_000).memory(16 << 20).timeout(Duration::from_secs(2));
    let acc = account.clone();
    e.register_fn("svc::get", &[HostType::Str], HostType::Str, move |a| match &a[0] {
        HostValue::Str(key) => acc.get(key).ok_or_else(|| format!("no key {}", key)).map(HostValue::Str),
        _ => unreachable!(),
    });
    let acc = account.clone();
    e.register_fn("svc::http_get", &[HostType::Str], HostType::Str, move |a| match &a[0] {
        // the network only through the host: allow-listed hosts, the host's own timeout and size cap, rate limit per account
        HostValue::Str(url) => acc.fetch_allowed(url).map(HostValue::Str),
        _ => unreachable!(),
    });
    e
}

fn run_user_script(e: &Engine, src: &str) -> Result<String, String> {
    let script = e.compile(src, "script.hrs").map_err(|d| d.render("script.hrs"))?;  // no `mod x;`: nothing read from disk
    let out = e.run(&script, &[]);
    match out.code {
        0 => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        _ => Err(out.stderr),       // panic, fuel, memory or time: the last line says which
    }
}
```

Choices behind it:

- Nothing is granted: `std::fs`, `std::net`, `std::process`, `env::var`
  and `ureq` do not compile (H013), so a script cannot reach the server's
  files, network or processes except through `svc::*`.
- Determinism: without `--allow-time` the clock is virtual, threads are
  fibers, `HashMap` iterates in insertion order; with the same host answers a
  script prints the same thing every time (and can be replayed).
- Fuel and VM heap limits apply during execution. The wall-time limit also
  covers async host calls. The VM captures output separately from the heap
  budget. Treat `Outcome::stderr` as untrusted text when you display it.
- The interpreter uses safe Rust. The Unix process module isolates the OS FFI
  calls. Run untrusted scripts with OS process limits and a large stack.
- Compile once per script version and reuse the `Script` for every run.

## Not yet

- Host functions taking or returning structs, maps or closures (today:
  scalars, strings, bytes, lists of strings — encode richer data as JSON and
  parse it with the `serde_json` battery).
- `use module::name;` for host functions (call them by their full path).
- An output size limit for captured stdout and stderr.
- `async` and `.await` in scripts, async stdin and snapshots of pending host calls.
