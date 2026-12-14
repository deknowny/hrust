// hrust_os battery: what operations scripts need and std does not have,
// as extension traits on std's types (the way `std::os::unix` extends std).
// A program that uses it names `hrust_os` explicitly, so it is still Rust:
// compiled by cargo, it depends on the `hrust-os` crate built from this file.
//
//     use hrust_os::process::{ChildExt, CommandExt, Signal};
//     let mut child = Command::new("server").process_group().spawn()?;
//     if child.wait_timeout(Duration::from_secs(5))?.is_none() {
//         child.signal_group(Signal::Terminate)?;
//     }

pub mod process {
    use std::process::{Child, Command, ExitStatus};
    use std::time::Duration;

    /// A Unix signal hrust can send.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Signal {
        Hangup,
        Interrupt,
        Terminate,
        Kill,
    }

    impl Signal {
        fn number(&self) -> u8 {
            match self {
                Signal::Hangup => 0,
                Signal::Interrupt => 1,
                Signal::Terminate => 2,
                Signal::Kill => 3,
            }
        }
    }

    /// The last of SIGHUP, SIGINT or SIGTERM the process received, or 0;
    /// signals are delivered this way under `hrust run --handle-signals`.
    pub fn pending_signal() -> i32 {
        hrust_rt::process_pending_signal()
    }

    pub trait CommandExt {
        /// Send stderr where stdout goes (`2>&1`).
        fn stderr_to_stdout(&mut self) -> &mut Command;
        /// Start the child in a new process group of its own (Unix), so
        /// `signal_group` reaches everything it starts.
        fn process_group(&mut self) -> &mut Command;
        /// Read stdin from a file (needs `--allow-read` for it).
        fn stdin_file(&mut self, path: &str) -> &mut Command;
        /// Write stdout to a file, created or truncated (needs `--allow-write`).
        fn stdout_file(&mut self, path: &str) -> &mut Command;
        /// Write stderr to a file, created or truncated (needs `--allow-write`).
        fn stderr_file(&mut self, path: &str) -> &mut Command;
    }

    impl CommandExt for Command {
        fn stderr_to_stdout(&mut self) -> &mut Command {
            self.__hrust_stderr_to_stdout();
            self
        }

        fn process_group(&mut self) -> &mut Command {
            self.__hrust_process_group(true);
            self
        }

        fn stdin_file(&mut self, path: &str) -> &mut Command {
            self.__hrust_files(path.to_string(), String::new(), String::new());
            self
        }

        fn stdout_file(&mut self, path: &str) -> &mut Command {
            self.__hrust_files(String::new(), path.to_string(), String::new());
            self
        }

        fn stderr_file(&mut self, path: &str) -> &mut Command {
            self.__hrust_files(String::new(), String::new(), path.to_string());
            self
        }
    }

    pub trait ChildExt {
        /// Close stdin and wait up to `timeout` (real time); `None` if the
        /// child is still running.
        fn wait_timeout(&mut self, timeout: Duration) -> Result<Option<ExitStatus>, std::io::Error>;
        /// Send `signal` to the child.
        fn signal(&mut self, signal: Signal) -> Result<(), std::io::Error>;
        /// Send `signal` to the child's process group (see
        /// `CommandExt::process_group`); signal descendants before reaping
        /// the leader.
        fn signal_group(&mut self, signal: Signal) -> Result<(), std::io::Error>;
        /// Whether the child exited, without reaping it (Linux, macOS).
        fn peek_exit(&mut self) -> Result<bool, std::io::Error>;
        /// Release the child's pipes now; a running child is killed and reaped
        /// (with its group, if it has one).
        fn close(self) -> Result<(), std::io::Error>;
    }

    impl ChildExt for Child {
        fn wait_timeout(&mut self, timeout: Duration) -> Result<Option<ExitStatus>, std::io::Error> {
            let millis = timeout.as_millis() as u64;
            Ok(hrust_rt::process_wait(self.__hrust_handle(), 2, millis)?.map(|(raw, code)| ExitStatus::__hrust_from(raw, code)))
        }

        fn signal(&mut self, signal: Signal) -> Result<(), std::io::Error> {
            hrust_rt::process_signal(self.__hrust_handle(), signal.number(), false)
        }

        fn signal_group(&mut self, signal: Signal) -> Result<(), std::io::Error> {
            hrust_rt::process_signal(self.__hrust_handle(), signal.number(), true)
        }

        fn peek_exit(&mut self) -> Result<bool, std::io::Error> {
            hrust_rt::process_peek_exit(self.__hrust_handle())
        }

        fn close(self) -> Result<(), std::io::Error> {
            hrust_rt::process_close(self.__hrust_handle())
        }
    }

    pub trait ExitStatusExt {
        /// The signal that terminated the process, if a signal did.
        fn signal(&self) -> Option<i32>;
    }

    impl ExitStatusExt for ExitStatus {
        fn signal(&self) -> Option<i32> {
            self.__hrust_signal()
        }
    }
}

pub mod fs {
    /// An advisory lock file (flock on Linux and macOS). Everyone who
    /// competes must lock the same path. Needs `--allow-write` for it.
    pub struct FileLock {
        handle: u64,
    }

    impl FileLock {
        pub fn open(path: &str) -> Result<FileLock, std::io::Error> {
            Ok(FileLock { handle: hrust_rt::lock_open(path.to_string())? })
        }

        /// Try to take the lock exclusively; `false` if someone holds it.
        pub fn try_lock(&mut self) -> Result<bool, std::io::Error> {
            hrust_rt::lock_try(self.handle, true)
        }

        /// Try to take the lock shared; several readers can hold it.
        pub fn try_lock_shared(&mut self) -> Result<bool, std::io::Error> {
            hrust_rt::lock_try(self.handle, false)
        }

        pub fn unlock(&mut self) -> Result<(), std::io::Error> {
            hrust_rt::lock_unlock(self.handle)
        }

        /// Release the lock and the file.
        pub fn close(self) -> Result<(), std::io::Error> {
            hrust_rt::lock_close(self.handle)
        }
    }

    /// Write a file atomically: the data goes to a staging file in the same
    /// directory, which then replaces `path` (readers see the old or the new
    /// contents, never a part). Needs `--allow-write`.
    pub fn write_atomic(path: &str, data: &[u8]) -> Result<(), std::io::Error> {
        hrust_rt::write_atomic(path.to_string(), data.to_vec())
    }
}
