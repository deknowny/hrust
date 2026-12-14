#![cfg(all(unix, feature = "signals"))]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn cli_tasks_can_clean_up_children_after_external_term() {
    let path = std::env::temp_dir().join(format!("hrust-signal-{}.hrs", std::process::id()));
    std::fs::write(
        &path,
        r#"
use hrust_os::process::{pending_signal, ChildExt, CommandExt, Signal};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

fn main() -> Result<(), std::io::Error> {
    let mut command = Command::new("sh");
    command.args(["-c", "trap 'exit 47' TERM; printf R; sleep 60 & wait"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).process_group();
    let mut child = command.spawn()?;
    let mut ready = [0u8; 1];
    child.stdout.as_mut().unwrap().read(&mut ready)?;
    assert_eq!(ready[0], 82);
    println!("ready");
    Command::new("sh").args(["-c", ":"]).status()?;
    let start = std::time::Instant::now();
    while pending_signal() == 0 {
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(Duration::from_millis(10));
    }
    child.signal_group(Signal::Terminate)?;
    assert_eq!(child.wait_timeout(Duration::from_secs(1))?.unwrap().code(), Some(47));
    child.close()?;
    std::process::exit(128 + pending_signal());
}
"#,
    )
    .unwrap();

    let mut host = Command::new(env!("CARGO_BIN_EXE_hrust"))
        .args(["run", "--handle-signals", "--allow-run=sh", "--allow-time"])
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(host.stdout.take().unwrap());
    let mut greeting = String::new();
    output.read_line(&mut greeting).unwrap();
    assert_eq!(greeting.trim(), "ready");
    assert!(Command::new("kill").args(["-TERM", &host.id().to_string()]).status().unwrap().success());
    assert_eq!(host.wait().unwrap().code(), Some(143));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn first_signal_requests_a_snapshot() {
    let path = std::env::temp_dir().join(format!("hrust-snapshot-signal-{}.hrs", std::process::id()));
    let snapshot = path.with_extension("hsnap");
    std::fs::write(&path, r#"fn main() { println!("ready"); std::io::stdout().flush().unwrap(); loop {} }"#).unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_hrust"))
        .args(["run", "--snapshot-on-signal", "--snapshot-out"])
        .arg(&snapshot)
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(host.stdout.take().unwrap());
    let mut greeting = String::new();
    output.read_line(&mut greeting).unwrap();
    assert_eq!(greeting.trim(), "ready");
    send_signal(&host, "-TERM");
    assert_eq!(wait_for_signal_exit(&mut host), Some(hrust::EXIT_SNAPSHOT));
    assert!(snapshot.metadata().unwrap().len() > 0);
    std::fs::remove_file(snapshot).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn second_signal_exits_while_snapshot_waits_for_a_checkpoint() {
    let path = std::env::temp_dir().join(format!("hrust-second-signal-{}.hrs", std::process::id()));
    std::fs::write(
        &path,
        r#"fn main() {
            println!("ready");
            std::io::stdin().read_line(&mut String::new()).unwrap();
        }"#,
    )
    .unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_hrust"))
        .args(["run", "--snapshot-on-signal"])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(host.stdout.take().unwrap());
    let mut greeting = String::new();
    output.read_line(&mut greeting).unwrap();
    assert_eq!(greeting.trim(), "ready");
    // Distinct signals cannot coalesce into one pending delivery.
    send_signal(&host, "-TERM");
    send_signal(&host, "-INT");
    assert_eq!(wait_for_signal_exit(&mut host), Some(130));
    std::fs::remove_file(path).unwrap();
}

fn send_signal(child: &std::process::Child, signal: &str) {
    assert!(Command::new("kill").args([signal, &child.id().to_string()]).status().unwrap().success());
}

fn wait_for_signal_exit(child: &mut std::process::Child) -> Option<i32> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("hrust did not exit after the signal");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
