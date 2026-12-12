#![cfg(all(unix, feature = "signals"))]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn cli_tasks_can_clean_up_children_after_external_term() {
    let path = std::env::temp_dir().join(format!("hrust-signal-{}.hrs", std::process::id()));
    std::fs::write(
        &path,
        r#"
use std::process::{pending_signal, Command, Signal, Stdio};

fn main() -> Result<(), std::io::Error> {
    let mut command = Command::new("sh");
    command.args(["-c", "trap 'exit 47' TERM; printf R; sleep 60 & wait"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).new_process_group(true);
    let mut child = command.spawn()?;
    assert_eq!(child.read_stdout(1)?, vec![82_u8]);
    println!("ready");
    Command::new("sh").args(["-c", ":"]).status()?;
    let start = std::time::Instant::now();
    while pending_signal() == 0 {
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.signal_group(Signal::Terminate)?;
    assert_eq!(child.wait_timeout(1000)?.unwrap().code(), Some(47));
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
