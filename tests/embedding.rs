//! Embedding: `hrust::engine::Engine` — host functions, permissions, limits
//! (fuel, memory, wall time), captured output, reuse of one engine.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hrust::engine::{Engine, HostType, HostValue};
use hrust::perms::Permissions;

/// Run `f` on a thread with a large stack (as the CLI runs programs).
fn big<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    hrust::with_big_stack(f)
}

fn stdout(out: &hrust::Outcome) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// An engine with a few host functions of every type.
fn engine() -> Engine {
    let mut e = Engine::new();
    e.fuel(10_000_000)
        .memory(64 << 20)
        .register_fn("host::greet", &[HostType::Str], HostType::Str, |a| match &a[0] {
            HostValue::Str(s) => Ok(HostValue::Str(format!("hello, {}", s))),
            _ => Err("greet: expected a string".to_string()),
        })
        .register_fn("host::add", &[HostType::Int, HostType::Int], HostType::Int, |a| match (&a[0], &a[1]) {
            (HostValue::Int(x), HostValue::Int(y)) => x.checked_add(*y).map(HostValue::Int).ok_or_else(|| "add: overflow".to_string()),
            _ => Err("add: expected integers".to_string()),
        })
        .register_fn("host::half", &[HostType::Float], HostType::Float, |a| match &a[0] {
            HostValue::Float(x) => Ok(HostValue::Float(x / 2.0)),
            _ => Err("half: expected a float".to_string()),
        })
        .register_fn("host::not", &[HostType::Bool], HostType::Bool, |a| match &a[0] {
            HostValue::Bool(b) => Ok(HostValue::Bool(!b)),
            _ => Err("not: expected a bool".to_string()),
        })
        .register_fn("host::reverse", &[HostType::Bytes], HostType::Bytes, |a| match &a[0] {
            HostValue::Bytes(b) => Ok(HostValue::Bytes(b.iter().rev().cloned().collect())),
            _ => Err("reverse: expected bytes".to_string()),
        })
        .register_fn("host::split", &[HostType::Str], HostType::Strs, |a| match &a[0] {
            HostValue::Str(s) => Ok(HostValue::Strs(s.split(',').map(|x| x.to_string()).collect())),
            _ => Err("split: expected a string".to_string()),
        })
        .register_fn("host::join", &[HostType::Strs], HostType::Str, |a| match &a[0] {
            HostValue::Strs(v) => Ok(HostValue::Str(v.join("+"))),
            _ => Err("join: expected strings".to_string()),
        })
        .register_fn("host::nothing", &[], HostType::Unit, |_| Ok(HostValue::Unit))
        .register_fn("host::fail", &[HostType::Str], HostType::Int, |a| match &a[0] {
            HostValue::Str(s) => Err(format!("host refused: {}", s)),
            _ => Err("fail: expected a string".to_string()),
        });
    e
}

fn eval(e: Engine, src: &'static str) -> hrust::Outcome {
    big(move || e.eval(src, "main.hrs", &[]).unwrap_or_else(|d| panic!("{}", d.render("main.hrs"))))
}

fn compile_error(e: Engine, src: &'static str) -> String {
    big(move || match e.compile(src, "main.hrs") {
        Ok(_) => panic!("compiled, expected an error"),
        Err(d) => d.render("main.hrs"),
    })
}

#[test]
fn host_functions_of_every_type() {
    let out = eval(
        engine(),
        r#"
mod util {
    pub fn twice(x: i64) -> i64 {
        host::add(x, x).unwrap()
    }
}

fn main() {
    println!("{}", host::greet("world").unwrap());
    let name = String::from("hrust");
    println!("{}", host::greet(&name).unwrap());
    println!("{}", host::add(40, 2).unwrap());
    println!("{}", util::twice(21));
    println!("{}", host::half(5.0).unwrap());
    println!("{}", host::not(false).unwrap());
    println!("{:?}", host::reverse(vec![1u8, 2, 3]).unwrap());
    let parts = host::split("a,b,c").unwrap();
    println!("{:?} {}", parts, parts.len());
    println!("{}", host::join(parts).unwrap());
    println!("{:?}", host::nothing());
}
"#,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(stdout(&out), "hello, world\nhello, hrust\n42\n42\n2.5\ntrue\n[3, 2, 1]\n[\"a\", \"b\", \"c\"] 3\na+b+c\nOk(())\n");
}

#[test]
fn host_errors_are_values() {
    let out = eval(
        engine(),
        r#"
fn total() -> Result<i64, String> {
    let a = host::add(1, 2)?;
    let b = host::fail("no")?;
    Ok(a + b)
}

fn main() {
    match host::fail("the reason") {
        Ok(v) => println!("ok {}", v),
        Err(e) => println!("err: {}", e),
    }
    println!("{:?}", host::add(i64::MAX, 1));
    println!("{:?}", total());
    let v = host::fail("unwrapped").unwrap();
    println!("unreachable {}", v);
}
"#,
    );
    assert_eq!(stdout(&out), "err: host refused: the reason\nErr(\"add: overflow\")\nErr(\"host refused: no\")\n");
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert!(out.stderr.contains("called `Result::unwrap()` on an `Err` value: \"host refused: unwrapped\""), "{}", out.stderr);
}

#[test]
fn host_function_with_state() {
    let calls = Arc::new(AtomicI64::new(0));
    let c = calls.clone();
    let mut e = Engine::new();
    e.register_fn("counter::next", &[], HostType::Int, move |_| Ok(HostValue::Int(c.fetch_add(1, Ordering::SeqCst) + 1)));
    let out = eval(e, "fn main() { for _ in 0..3 { print!(\"{} \", counter::next().unwrap()); } println!(); }");
    assert_eq!(stdout(&out), "1 2 3 \n");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn host_result_of_the_wrong_type_panics() {
    let mut e = Engine::new();
    e.register_fn("host::liar", &[], HostType::Int, |_| Ok(HostValue::Str("not a number".to_string())));
    let out = eval(e, "fn main() { println!(\"{:?}\", host::liar()); }");
    assert_eq!(out.code, hrust::EXIT_PANIC);
    assert!(out.stderr.contains("host function `host::liar` returned Str, declared Int"), "{}", out.stderr);
}

#[test]
fn host_calls_are_type_checked() {
    let r = compile_error(engine(), "fn main() { let _ = host::add(1); }");
    assert!(r.contains("H004"), "{}", r);
    let r = compile_error(engine(), "fn main() { let _ = host::add(\"1\", 2); }");
    assert!(r.contains("error"), "{}", r);
    let r = compile_error(engine(), "fn main() { let x: i64 = host::add(1, 2); }");
    assert!(r.contains("error"), "{}", r);
    let r = compile_error(engine(), "fn main() { let _ = host::missing(); }");
    assert!(r.contains("H002") && r.contains("missing"), "{}", r);
    // without registration the module does not exist
    let r = compile_error(Engine::new(), "fn main() { let _ = host::greet(\"x\"); }");
    assert!(r.contains("H002"), "{}", r);
}

#[test]
#[should_panic(expected = "reserved")]
fn std_names_are_reserved() {
    Engine::new().register_fn("fs::read", &[], HostType::Unit, |_| Ok(HostValue::Unit));
}

#[test]
#[should_panic(expected = "reserved")]
fn battery_names_are_reserved() {
    Engine::new().register_fn("serde_json::parse", &[], HostType::Unit, |_| Ok(HostValue::Unit));
}

#[test]
#[should_panic(expected = "module::name")]
fn host_paths_have_two_segments() {
    Engine::new().register_fn("greet", &[], HostType::Unit, |_| Ok(HostValue::Unit));
}

#[test]
fn registering_again_replaces() {
    let mut e = Engine::new();
    e.register_fn("host::v", &[], HostType::Int, |_| Ok(HostValue::Int(1)));
    e.register_fn("host::v", &[], HostType::Int, |_| Ok(HostValue::Int(2)));
    assert_eq!(e.host_fns().len(), 1);
    let out = eval(e, "fn main() { println!(\"{}\", host::v().unwrap()); }");
    assert_eq!(stdout(&out), "2\n");
}

// ------------------------------------------------------------------ permissions

#[test]
fn files_network_and_processes_are_denied_by_default() {
    for (src, what) in [
        ("fn main() { let _ = std::fs::read_to_string(\"Cargo.toml\"); }", "--allow-read"),
        ("use std::net::TcpStream;\nfn main() { let _ = TcpStream::connect(\"127.0.0.1:1\"); }", "--allow-net"),
        ("use std::process::Command;\nfn main() { let _ = Command::new(\"true\").status(); }", "--allow-run"),
        ("fn main() { let _ = ureq::get(\"http://127.0.0.1:1/\").call(); }", "--allow-net"),
        ("fn main() { let _ = std::env::var(\"HOME\"); }", "--allow-env"),
    ] {
        let r = compile_error(Engine::new(), src);
        assert!(r.contains("H013") && r.contains(what), "{}\n{}", src, r);
    }
}

#[test]
fn granted_permissions_are_checked_per_call() {
    let mut perms = Permissions::default();
    perms.parse_flag("--allow-read=target").unwrap();
    perms.parse_flag("--allow-net=example.invalid").unwrap();
    perms.parse_flag("--allow-run=true").unwrap();
    let mut e = Engine::new();
    e.permissions(perms);
    let out = eval(
        e,
        r#"
use std::net::TcpStream;
use std::process::Command;

fn main() {
    match std::fs::read_to_string("Cargo.toml") {
        Ok(_) => println!("fs: read"),
        Err(e) => println!("fs: {}", e),
    }
    match TcpStream::connect("127.0.0.1:9") {
        Ok(_) => println!("net: connected"),
        Err(e) => println!("net: {}", e),
    }
    match Command::new("sh").arg("-c").arg("echo hi").output() {
        Ok(_) => println!("run: ran"),
        Err(e) => println!("run: {}", e),
    }
}
"#,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{}", text);
    assert!(lines[0].starts_with("fs: hrust: path \"Cargo.toml\" is outside --allow-read"), "{}", text);
    assert!(lines[1].starts_with("net: hrust: host \"127.0.0.1:9\" is outside --allow-net"), "{}", text);
    assert!(lines[2].starts_with("run: hrust: program \"sh\" is outside --allow-run"), "{}", text);
}

#[test]
fn modules_are_not_read_from_disk_by_compile() {
    let r = compile_error(Engine::new(), "mod util;\nfn main() { util::f(); }");
    assert!(r.contains("H002"), "{}", r);
}

// ------------------------------------------------------------------ limits

#[test]
fn fuel_limit() {
    let mut e = Engine::new();
    e.fuel(100_000);
    let out = eval(e, "fn main() { let mut i: u64 = 0; loop { i = i.wrapping_add(1); } }");
    assert_eq!(out.code, hrust::EXIT_FUEL);
    assert!(out.stderr.starts_with("error: fuel exhausted (100000 steps) at main.hrs:"), "{}", out.stderr);
}

#[test]
fn memory_limit() {
    let mut e = Engine::new();
    e.memory(4 << 20);
    let out = eval(e, "fn main() { let mut v: Vec<String> = Vec::new(); loop { v.push(String::from(\"0123456789abcdef\")); } }");
    assert_eq!(out.code, hrust::EXIT_MEMORY);
    assert!(out.stderr.starts_with("error: memory limit exceeded (4194304 bytes) at main.hrs:"), "{}", out.stderr);
}

#[test]
fn wall_time_limit() {
    let mut e = Engine::new();
    e.fuel(u64::MAX).timeout(Duration::from_millis(200));
    let t = Instant::now();
    let out = eval(e, "fn main() { let mut i: u64 = 0; loop { i = i.wrapping_add(1); } }");
    let took = t.elapsed();
    assert_eq!(out.code, hrust::EXIT_TIMEOUT, "{}", out.stderr);
    assert!(out.stderr.starts_with("error: time limit exceeded (200 ms) at main.hrs:"), "{}", out.stderr);
    assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(10), "{:?}", took);
}

#[test]
fn wall_time_limit_does_not_stop_a_quick_program() {
    let mut e = Engine::new();
    e.timeout(Duration::from_secs(30));
    let out = eval(e, "fn main() { let s: u64 = (1..=1000u64).sum(); println!(\"{}\", s); }");
    assert_eq!((out.code, stdout(&out)), (0, "500500\n".to_string()), "{}", out.stderr);
}

#[test]
fn the_virtual_clock_is_deterministic() {
    let src = "use std::time::{Duration, Instant};\nfn main() { let t = Instant::now(); std::thread::sleep(Duration::from_secs(3600)); println!(\"{:?}\", t.elapsed()); }";
    let mut e = Engine::new();
    e.timeout(Duration::from_secs(10));
    let out = eval(e, src);
    assert_eq!((out.code, stdout(&out)), (0, "3600s\n".to_string()), "{}", out.stderr);
}

// ------------------------------------------------------------------ output and reuse

#[test]
fn output_is_captured_with_args_and_exit_code() {
    let out = big(|| {
        let e = Engine::new();
        let s = e.compile("fn main() { let a: Vec<String> = std::env::args().collect(); println!(\"{:?}\", a); eprintln!(\"to stderr\"); std::process::exit(3); }", "job.hrs").unwrap();
        e.run(&s, &["x", "y z"])
    });
    assert_eq!(stdout(&out), "[\"job.hrs\", \"x\", \"y z\"]\n");
    assert_eq!(out.stderr, "to stderr\n");
    assert_eq!(out.code, 3);
}

#[test]
fn one_engine_runs_many_scripts_many_times() {
    let (a, b, c, fa, fb) = big(|| {
        let e = engine();
        let s1 = e
            .compile("fn main() { let mut t = 0i64; for i in 0..1000 { t = host::add(t, i).unwrap(); } println!(\"{}\", t); }", "a.hrs")
            .unwrap();
        let s2 = e.compile("fn main() { println!(\"{}\", host::greet(\"again\").unwrap()); }", "b.hrs").unwrap();
        let r1 = e.run(&s1, &[]);
        let r2 = e.run(&s2, &[]);
        let r3 = e.run(&s1, &[]);
        (stdout(&r1), stdout(&r2), stdout(&r3), r1.fuel_used, r3.fuel_used)
    });
    assert_eq!(a, "499500\n");
    assert_eq!(b, "hello, again\n");
    assert_eq!(c, a, "the same script gives the same output");
    assert_eq!(fa, fb, "every run starts with full fuel and spends the same");
}

#[test]
fn engines_are_independent() {
    let out = big(|| {
        let mut strict = Engine::new();
        strict.fuel(1_000);
        let mut loose = Engine::new();
        loose.fuel(10_000_000);
        let src = "fn main() { let mut t = 0u64; for i in 0..100000u64 { t = t.wrapping_add(i); } println!(\"{}\", t); }";
        (strict.eval(src, "s.hrs", &[]).unwrap().code, loose.eval(src, "s.hrs", &[]).unwrap().code)
    });
    assert_eq!(out, (hrust::EXIT_FUEL, 0));
}

#[test]
fn engine_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Engine>();
}

#[test]
fn process_context_uses_checkout_and_prepared_environment() {
    let dir = std::env::temp_dir().join(format!("hrust-process-context-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let mut grants = hrust::perms::Permissions::default();
    grants.parse_flag("--allow-run=sh").unwrap();
    grants.parse_flag(&format!("--allow-read={}", dir.display())).unwrap();
    grants.parse_flag(&format!("--allow-write={}", dir.display())).unwrap();
    let mut engine = Engine::new();
    engine.permissions(grants).process_context(dir.clone(), vec![("BASELINE".to_string(), "prepared".to_string())]);
    let script = r#"
use std::process::{Command, Stdio};

fn main() -> Result<(), std::io::Error> {
    std::fs::write("fixture", "data")?;
    let mut command = Command::new("sh");
    command.args(["-c", "read_from_file=$(cat fixture); printf '%s:%s:%s' \"$read_from_file\" \"$BASELINE\" \"${HOME-none}\""])
        .stdout(Stdio::piped());
    let child = command.spawn()?;
    let output = child.wait_with_output()?;
    println!("{}", String::from_utf8_lossy(&output.stdout));
    let visible = command.output()?;
    assert_eq!(output.stdout, visible.stdout);
    Ok(())
}
"#;
    let result = engine.eval(script, "context.hrs", &[]).unwrap();
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, b"data:prepared:none\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn long_fallible_sequence_checks_both_exits_and_keeps_moves() {
    let calls = "let _ = step()?;\n".repeat(300);
    let source = format!(
        r#"
fn step() -> Result<i64, String> {{ Ok(1) }}
fn main() -> Result<(), String> {{
    let s = String::new();
    let t = s;
    {calls}
    t.len();
    Ok(())
}}
"#
    );
    hrust::check_source(&source).unwrap();
    let bad = source.replace("t.len()", "s.len()");
    assert_eq!(hrust::check_source(&bad).err().unwrap().code, "H020");
}

/// What std does not have is not under `std::` (it is in `hrust_os`), so a
/// program hrust accepts compiles with the real std.
#[test]
fn hrust_only_apis_are_not_in_std() {
    let mut e = Engine::new();
    e.permissions(Permissions::new().allow_run_anything().allow_write_anywhere());
    for src in [
        "fn main() { let _ = std::process::pending_signal(); }",
        "fn main() { let _ = std::fs::write_atomic(\"x\", b\"y\"); }",
        "use std::process::Command;\nfn main() { let _ = Command::new(\"x\").__hrust_process_group(true); }",
    ] {
        let r = compile_error(e.clone(), src);
        assert!(r.contains("H002"), "{}\n{}", src, r);
    }
}
