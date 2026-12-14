use std::future::pending;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hrust::engine::{Engine, Exit, HostType, HostValue, Interrupt, Script};
use tokio::sync::{Barrier, Notify};

const WATCHDOG: Duration = Duration::from_secs(10);

fn compile(engine: &Engine, source: &'static str, name: &'static str) -> Script {
    let engine = engine.clone();
    hrust::with_big_stack(move || engine.compile(source, name).unwrap_or_else(|diag| panic!("{}", diag.render(name))))
}

#[tokio::test]
async fn many_scripts_share_one_executor() {
    const RUNS: usize = 16;
    let mut engine = Engine::new();
    let barrier = Arc::new(Barrier::new(RUNS));
    engine.async_fn("host::value", &[HostType::Str], HostType::Str, move |mut args| {
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            Ok(args.remove(0))
        }
    });
    engine.register_fn("host::offset", &[], HostType::Int, |_| Ok(HostValue::Int(5)));
    let script = compile(
        &engine,
        r#"fn main() {
                let value = std::env::args().nth(1).unwrap();
                println!("{} {}", host::value(&value).unwrap(), host::offset().unwrap());
            }"#,
        "parallel.hrs",
    );
    let tasks = (0..RUNS).map(|i| tokio::spawn(engine.run_async(&script, &[&i.to_string()]))).collect::<Vec<_>>();
    tokio::time::timeout(WATCHDOG, async {
        for (i, task) in tasks.into_iter().enumerate() {
            let out = task.await.unwrap();
            assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
            assert_eq!(out.stdout, format!("{i} 5\n").into_bytes());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn parked_fibers_and_native_callbacks_resume_once() {
    let mut engine = Engine::new();
    let barrier = Arc::new(Barrier::new(2));
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_seen_by_host = calls.clone();
    engine.async_fn("host::value", &[HostType::Int], HostType::Int, move |mut args| {
        let barrier = barrier.clone();
        calls_seen_by_host.fetch_add(1, Ordering::SeqCst);
        async move {
            barrier.wait().await;
            Ok(args.remove(0))
        }
    });
    let script = compile(
        &engine,
        r#"fn main() {
                let child = std::thread::spawn(|| host::value(7).unwrap());
                let values: Vec<i64> = vec![3i64].into_iter().map(|n| host::value(n).unwrap()).collect();
                println!("{} {}", values[0], child.join().unwrap());
            }"#,
        "fibers.hrs",
    );
    let out = tokio::time::timeout(WATCHDOG, engine.run_async(&script, &[])).await.unwrap();
    assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
    assert_eq!(out.stdout, b"3 7\n");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

fn pending_engine(started: Arc<Notify>, dropped: Arc<Notify>) -> Engine {
    let mut engine = Engine::new();
    engine.async_fn("host::wait", &[], HostType::Unit, move |_| {
        let guard = NotifyOnDrop(dropped.clone());
        let started = started.clone();
        async move {
            let _guard = guard;
            started.notify_one();
            pending().await
        }
    });
    engine
}

#[tokio::test]
async fn cancelling_drops_the_host_future() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let engine = pending_engine(started.clone(), dropped.clone());
    let script = compile(&engine, "fn main() { host::wait().unwrap(); }", "cancel.hrs");
    let task = tokio::spawn(engine.run_async(&script, &[]));
    tokio::time::timeout(WATCHDOG, started.notified()).await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(WATCHDOG, dropped.notified()).await.unwrap();
}

#[tokio::test]
async fn engine_timeout_stops_a_pending_host_call() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let mut engine = pending_engine(started.clone(), dropped.clone());
    engine.timeout(Duration::from_millis(500));
    let script = compile(&engine, "fn main() { host::wait().unwrap(); }", "timeout.hrs");
    let task = tokio::spawn(engine.run_async(&script, &[]));
    tokio::time::timeout(WATCHDOG, started.notified()).await.unwrap();
    let out = tokio::time::timeout(WATCHDOG, task).await.unwrap().unwrap();
    assert_eq!(out.exit, Exit::Timeout, "{}", out.stderr);
    tokio::time::timeout(WATCHDOG, dropped.notified()).await.unwrap();
}

#[tokio::test]
async fn host_errors_are_script_results() {
    let mut engine = Engine::new();
    engine.async_fn("host::fail", &[], HostType::Unit, |_| async { Err("service unavailable".into()) });
    let handled = compile(&engine, r#"fn main() { println!("{}", host::fail().unwrap_err()); }"#, "handled.hrs");
    let out = engine.run_async(&handled, &[]).await;
    assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
    assert_eq!(out.stdout, b"service unavailable\n");
    let script = compile(&engine, "fn main() { host::fail().unwrap(); }", "panic.hrs");
    let out = engine.run_async(&script, &[]).await;
    assert_eq!(out.exit, Exit::Panic);
    assert!(out.stderr.contains("called `Result::unwrap()` on an `Err` value: \"service unavailable\""), "{}", out.stderr);
    assert!(engine.run(&script, &[]).stderr.contains("Engine::run_async"));
}

#[tokio::test]
async fn checkpoints_still_enforce_fuel_and_host_interrupts() {
    let mut engine = Engine::new();
    let spin = compile(&engine, "fn main() { loop {} }", "spin.hrs");
    engine.fuel(10_000);
    assert_eq!(engine.run_async(&spin, &[]).await.exit, Exit::OutOfFuel);
    let checks = AtomicUsize::new(0);
    engine.set_interrupt(move || if checks.fetch_add(1, Ordering::SeqCst) == 0 { Interrupt::Continue } else { Interrupt::Stop });
    assert_eq!(engine.run_async(&spin, &[]).await.exit, Exit::Interrupted);
    assert_eq!(engine.run(&spin, &[]).exit, Exit::Interrupted);
}

#[tokio::test]
async fn real_sleeps_overlap_on_one_tokio_runtime() {
    let mut engine = Engine::new();
    let entered = Arc::new(Barrier::new(2));
    engine.async_fn("host::entered", &[], HostType::Unit, move |_| {
        let entered = entered.clone();
        async move {
            entered.wait().await;
            Ok(HostValue::Unit)
        }
    });
    let script = compile(
        &engine,
        "fn main() { host::entered().unwrap(); std::thread::sleep(std::time::Duration::from_millis(400)); }",
        "real-sleep.hrs",
    );
    let before = std::time::Instant::now();
    let (a, b) = tokio::time::timeout(WATCHDOG, async { tokio::join!(engine.run_async(&script, &[]), engine.run_async(&script, &[])) })
        .await
        .unwrap();
    assert_eq!(a.exit, Exit::Code(0), "{}", a.stderr);
    assert_eq!(b.exit, Exit::Code(0), "{}", b.stderr);
    let elapsed = before.elapsed();
    assert!(elapsed >= Duration::from_millis(400) && elapsed < Duration::from_millis(750), "{elapsed:?}");
}

#[tokio::test]
async fn a_parked_sleep_is_cancelled() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let mut engine = Engine::new();
    let (timer_started, timer_dropped) = (started.clone(), dropped.clone());
    engine.async_sleep(move |_| {
        let started = timer_started.clone();
        let guard = NotifyOnDrop(timer_dropped.clone());
        async move {
            let _guard = guard;
            started.notify_one();
            pending().await
        }
    });
    let script = compile(&engine, "fn main() { std::thread::sleep(std::time::Duration::from_secs(60)); }", "cancel-sleep.hrs");
    let task = tokio::spawn(engine.run_async(&script, &[]));
    tokio::time::timeout(WATCHDOG, started.notified()).await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(WATCHDOG, dropped.notified()).await.unwrap();
}

#[tokio::test]
async fn timeout_counts_sleep_and_virtual_mode_remains_available() {
    let mut engine = Engine::new();
    engine.timeout(Duration::from_millis(200));
    let script = compile(
        &engine,
        "fn main() { let t = std::time::Instant::now(); std::thread::sleep(std::time::Duration::from_secs(10)); println!(\"{}\", t.elapsed().as_secs()); }",
        "sleep-timeout.hrs",
    );
    let out = tokio::time::timeout(WATCHDOG, engine.run_async(&script, &[])).await.unwrap();
    assert_eq!(out.exit, Exit::Timeout, "{}", out.stderr);
    assert!(out.stdout.is_empty());
    engine.virtual_async_sleep(true);
    let virtual_run = engine.run_async(&script, &[]).await;
    assert_eq!(virtual_run.exit, Exit::Code(0), "{}", virtual_run.stderr);
    assert_eq!(virtual_run.stdout, b"10\n");
    assert_eq!(virtual_run.fuel_used, engine.run(&script, &[]).fuel_used);

    let short = compile(&engine, "fn main() { std::thread::sleep(std::time::Duration::from_millis(5)); }", "sleep-fuel.hrs");
    engine.virtual_async_sleep(false);
    let normal = tokio::time::timeout(WATCHDOG, engine.run_async(&short, &[])).await.unwrap();
    assert_eq!(normal.exit, Exit::Code(0), "{}", normal.stderr);
    assert_eq!(normal.fuel_used, engine.run(&short, &[]).fuel_used);
}

#[tokio::test]
async fn channel_receive_waits_for_a_fiber_with_async_host_input() {
    let mut engine = Engine::new();
    let (send, receive) = tokio::sync::oneshot::channel();
    let receive = std::sync::Mutex::new(Some(receive));
    let started = Arc::new(Notify::new());
    let entered = started.clone();
    engine.async_fn("host::receive", &[], HostType::Int, move |_| {
        let receive = receive.lock().unwrap().take().unwrap();
        let entered = entered.clone();
        async move {
            entered.notify_one();
            receive.await.map(HostValue::Int).map_err(|error| error.to_string())
        }
    });
    let script = compile(
        &engine,
        r#"fn main() {
            let (send, receive) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                send.send(host::receive().unwrap()).unwrap();
            });
            println!("{}", receive.recv().unwrap());
            worker.join().unwrap();
        }"#,
        "channel.hrs",
    );
    let out = tokio::time::timeout(WATCHDOG, async {
        let task = tokio::spawn(engine.run_async(&script, &[]));
        started.notified().await;
        send.send(42).unwrap();
        task.await.unwrap()
    })
    .await
    .unwrap();
    assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
    assert_eq!(out.stdout, b"42\n");
}

#[tokio::test]
async fn sleep_parks_only_the_calling_fiber() {
    let engine = Engine::new();
    let script = compile(
        &engine,
        r#"fn main() {
            let (send, receive) = std::sync::mpsc::channel();
            let sleeper = std::thread::spawn(move || {
                send.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(100));
                println!("awake");
            });
            receive.recv().unwrap();
            println!("other");
            sleeper.join().unwrap();
        }"#,
        "sleep-fiber.hrs",
    );
    let out = tokio::time::timeout(WATCHDOG, engine.run_async(&script, &[])).await.unwrap();
    assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
    assert_eq!(out.stdout, b"other\nawake\n");
}
