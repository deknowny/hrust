use std::collections::HashMap;
use std::fs::File;
use std::io::{self, PipeReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Status = (i32, i32);
pub type Captured = (i32, i32, Vec<u8>, Vec<u8>);

pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub removed: Vec<String>,
    pub clear: bool,
    pub dir: String,
    pub modes: (u8, u8, u8),
    pub group: bool,
    pub input: u64,
    pub files: [Option<PathBuf>; 3],
    pub merge_stderr: bool,
}

#[derive(Default)]
pub struct Processes(HashMap<u64, Arc<Mutex<Process>>>);

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl Processes {
    pub fn spawn(&mut self, launch: Launch) -> io::Result<u64> {
        let mut command = Command::new(launch.program);
        command.args(launch.args);
        if launch.clear {
            command.env_clear();
        }
        command.envs(launch.envs);
        for key in launch.removed {
            command.env_remove(key);
        }
        if !launch.dir.is_empty() {
            command.current_dir(launch.dir);
        }

        #[cfg(all(unix, feature = "unix-process"))]
        if launch.group {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(not(all(unix, feature = "unix-process")))]
        if launch.group {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "process groups require Unix process support"));
        }

        let stdio = |mode: u8, file: Option<PathBuf>, input: bool| match file {
            Some(path) if input => File::open(path).map(Stdio::from),
            Some(path) => File::create(path).map(Stdio::from),
            None => Ok(match mode {
                1 => Stdio::inherit(),
                2 => Stdio::piped(),
                _ => Stdio::null(),
            }),
        };
        let [input_path, output_path, error_path] = launch.files;
        let mut merged_reader = None;
        if launch.merge_stderr {
            if let Some(output) = output_path {
                let log = File::create(output)?;
                command.stdout(log.try_clone()?).stderr(log);
            } else if launch.modes.1 == 2 {
                let (reader, writer) = io::pipe()?;
                command.stdout(Stdio::from(writer.try_clone()?)).stderr(Stdio::from(writer));
                merged_reader = Some(reader);
            } else {
                match launch.modes.1 {
                    1 => {
                        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
                    }
                    _ => {
                        command.stdout(Stdio::null()).stderr(Stdio::null());
                    }
                }
            }
        } else {
            match (output_path, error_path) {
                (Some(output), Some(error)) if output == error => {
                    let log = File::create(output)?;
                    command.stdout(log.try_clone()?).stderr(log);
                }
                (output, error) => {
                    command.stdout(stdio(launch.modes.1, output, false)?);
                    command.stderr(stdio(launch.modes.2, error, false)?);
                }
            }
        }
        command.stdin(if launch.input != 0 {
            self.get(launch.input)?.lock().unwrap_or_else(|e| e.into_inner()).take_output()?
        } else {
            stdio(launch.modes.0, input_path, true)?
        });

        let child = command.spawn()?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        self.0.insert(token, Arc::new(Mutex::new(Process { child: Some(child), status: None, group: launch.group, merged_reader })));
        Ok(token)
    }

    pub fn get(&self, token: u64) -> io::Result<Arc<Mutex<Process>>> {
        self.0.get(&token).cloned().ok_or_else(|| invalid("unknown or closed child handle"))
    }

    pub fn close(&mut self, token: u64) -> io::Result<()> {
        self.0.remove(&token).map(|_| ()).ok_or_else(|| invalid("unknown or closed child handle"))
    }

    #[allow(dead_code)]
    pub fn live(&self) -> bool {
        self.0.values().any(|process| process.lock().unwrap_or_else(|e| e.into_inner()).child.is_some())
    }
}

pub struct Process {
    child: Option<Child>,
    status: Option<ExitStatus>,
    group: bool,
    merged_reader: Option<PipeReader>,
}

fn wait_status(status: ExitStatus) -> Status {
    #[cfg(unix)]
    let raw = std::os::unix::process::ExitStatusExt::into_raw(status);
    #[cfg(not(unix))]
    let raw = status.code().unwrap_or(1) << 8;
    (raw, status.code().unwrap_or(i32::MIN))
}

impl Process {
    fn child(&mut self) -> io::Result<&mut Child> {
        self.child.as_mut().ok_or_else(|| invalid("child has already been waited on"))
    }

    pub fn id(&mut self) -> io::Result<u32> {
        Ok(self.child()?.id())
    }

    fn take_output(&mut self) -> io::Result<Stdio> {
        if let Some(reader) = self.merged_reader.take() {
            return Ok(Stdio::from(reader));
        }
        self.child()?.stdout.take().map(Stdio::from).ok_or_else(|| invalid("child has no available stdout pipe"))
    }

    pub fn close_input(&mut self) -> io::Result<()> {
        self.child()?.stdin.take();
        Ok(())
    }

    pub fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let input = self.child()?.stdin.as_mut().ok_or_else(|| invalid("child has no open stdin pipe"))?;
        input.write(data)
    }

    pub fn read(&mut self, stderr: bool, max: usize) -> io::Result<Vec<u8>> {
        let reader: &mut dyn Read = if stderr {
            self.child()?.stderr.as_mut().ok_or_else(|| invalid("child has no open stderr pipe"))?
        } else if let Some(reader) = self.merged_reader.as_mut() {
            reader
        } else {
            self.child
                .as_mut()
                .ok_or_else(|| invalid("child has already been waited on"))?
                .stdout
                .as_mut()
                .ok_or_else(|| invalid("child has no open stdout pipe"))?
        };
        // One host read, with a bounded allocation even for untrusted scripts.
        let mut buffer = vec![0; max.min(1024 * 1024)];
        let count = loop {
            match reader.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => break result?,
            }
        };
        buffer.truncate(count);
        Ok(buffer)
    }

    pub fn peek_exit(&mut self) -> io::Result<bool> {
        if self.status.is_some() {
            return Ok(true);
        }
        if !self.group {
            return Ok(self.try_wait()?.is_some());
        }
        #[cfg(all(feature = "unix-process", any(target_os = "linux", target_os = "macos")))]
        {
            use rustix::process::{waitid, WaitId, WaitIdOptions};
            let pid = signal_pid(self.child()?.id())?;
            loop {
                match waitid(WaitId::Pid(pid), WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG) {
                    Err(rustix::io::Errno::INTR) => continue,
                    result => return Ok(result?.is_some()),
                }
            }
        }
        #[cfg(not(all(feature = "unix-process", any(target_os = "linux", target_os = "macos"))))]
        Err(io::Error::new(io::ErrorKind::Unsupported, "non-reaping process group polling is unavailable"))
    }

    pub fn try_wait(&mut self) -> io::Result<Option<Status>> {
        if let Some(status) = self.status {
            return Ok(Some(wait_status(status)));
        }
        if let Some(status) = self.child()?.try_wait()? {
            self.status = Some(status);
        }
        Ok(self.status.map(wait_status))
    }

    pub fn wait_timeout(&mut self, timeout: Option<Duration>) -> io::Result<Option<Status>> {
        if let Some(status) = self.status {
            return Ok(Some(wait_status(status)));
        }
        self.close_input()?;
        let Some(timeout) = timeout else {
            let status = self.child()?.wait()?;
            self.status = Some(status);
            return Ok(Some(wait_status(status)));
        };
        let now = Instant::now();
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            let remaining = timeout.saturating_sub(now.elapsed());
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    pub fn collect(&mut self) -> io::Result<Captured> {
        let child = self.child.take().ok_or_else(|| invalid("child output has already been collected"))?;
        let merged = self.merged_reader.take();
        let (status, stdout, stderr) = if let Some(mut reader) = merged {
            let drain = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                reader.read_to_end(&mut bytes).map(|_| bytes)
            });
            let Output { status, stderr, .. } = child.wait_with_output()?;
            let stdout = drain.join().map_err(|_| io::Error::other("merged stdout reader panicked"))??;
            (status, stdout, stderr)
        } else {
            let Output { status, stdout, stderr } = child.wait_with_output()?;
            (status, stdout, stderr)
        };
        self.status = Some(status);
        let (raw, code) = wait_status(status);
        Ok((raw, code, stdout, stderr))
    }

    pub fn signal(&mut self, name: u8, group: bool) -> io::Result<()> {
        if self.status.is_some() {
            return Err(invalid("child has already exited"));
        }
        if group && !self.group {
            return Err(invalid("child has no private process group"));
        }
        let child = self.child()?;
        if name == 3 && !group {
            return child.kill();
        }
        #[cfg(all(unix, feature = "unix-process"))]
        {
            use rustix::process::{kill_process, kill_process_group, Signal};
            let signal = match name {
                0 => Signal::HUP,
                1 => Signal::INT,
                2 => Signal::TERM,
                3 => Signal::KILL,
                _ => return Err(invalid("unknown signal")),
            };
            let pid = signal_pid(child.id())?;
            // Only signal a child that has not been reaped. The private group,
            // when requested, was assigned the child's PID before exec.
            if group {
                kill_process_group(pid, signal)?;
            } else {
                kill_process(pid, signal)?;
            }
            Ok(())
        }
        #[cfg(not(all(unix, feature = "unix-process")))]
        Err(io::Error::new(io::ErrorKind::Unsupported, "Unix signal delivery is unavailable"))
    }
}

#[cfg(all(unix, feature = "unix-process"))]
fn signal_pid(id: u32) -> io::Result<rustix::process::Pid> {
    i32::try_from(id).ok().and_then(rustix::process::Pid::from_raw).filter(|pid| !pid.is_init()).ok_or_else(|| invalid("invalid child PID"))
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.status.is_none() && self.child.is_some() {
            let _ = self.signal(3, self.group);
            if let Some(child) = &mut self.child {
                let _ = child.wait();
            }
        }
    }
}
