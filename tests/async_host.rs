use std::future::pending;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hrust::engine::{Engine, Exit, HostType, HostValue, Interrupt};
use tokio::sync::{Barrier, Notify};

const WATCHDOG: Duration = Duration::from_secs(10);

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
    let script = engine
        .compile(
            r#"fn main() {
                let value = std::env::args().nth(1).unwrap();
                println!("{} {}", host::value(&value).unwrap(), host::offset().unwrap());
            }"#,
            "parallel.hrs",
        )
        .unwrap();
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
    let script = engine
        .compile(
            r#"fn main() {
                let child = std::thread::spawn(|| host::value(7).unwrap());
                let values: Vec<i64> = vec![3i64].into_iter().map(|n| host::value(n).unwrap()).collect();
                println!("{} {}", values[0], child.join().unwrap());
            }"#,
            "fibers.hrs",
        )
        .unwrap();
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
    let script = engine.compile("fn main() { host::wait().unwrap(); }", "cancel.hrs").unwrap();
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
    let script = engine.compile("fn main() { host::wait().unwrap(); }", "timeout.hrs").unwrap();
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
    let handled = engine.compile(r#"fn main() { println!("{}", host::fail().unwrap_err()); }"#, "handled.hrs").unwrap();
    let out = engine.run_async(&handled, &[]).await;
    assert_eq!(out.exit, Exit::Code(0), "{}", out.stderr);
    assert_eq!(out.stdout, b"service unavailable\n");
    let script = engine.compile("fn main() { host::fail().unwrap(); }", "panic.hrs").unwrap();
    let out = engine.run_async(&script, &[]).await;
    assert_eq!(out.exit, Exit::Panic);
    assert!(out.stderr.contains("called `Result::unwrap()` on an `Err` value: \"service unavailable\""), "{}", out.stderr);
    assert!(engine.run(&script, &[]).stderr.contains("Engine::run_async"));
}

#[tokio::test]
async fn checkpoints_still_enforce_fuel_and_host_interrupts() {
    let mut engine = Engine::new();
    let spin = engine.compile("fn main() { loop {} }", "spin.hrs").unwrap();
    engine.fuel(10_000);
    assert_eq!(engine.run_async(&spin, &[]).await.exit, Exit::OutOfFuel);
    let checks = AtomicUsize::new(0);
    engine.set_interrupt(move || if checks.fetch_add(1, Ordering::SeqCst) == 0 { Interrupt::Continue } else { Interrupt::Stop });
    assert_eq!(engine.run_async(&spin, &[]).await.exit, Exit::Interrupted);
    assert_eq!(engine.run(&spin, &[]).exit, Exit::Interrupted);
}
