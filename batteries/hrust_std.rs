//! The std of a `.hrs` program compiled by rustc: the crate `hrust-std`. The
//! program's Cargo.toml names it as its `std` (`std = { package = "hrust-std" }`), so
//! the program — the same `.hrs` source, unchanged — and the batteries see
//! std through it: everything is std's own (`pub use ::std::*`), except the
//! parts the VM gates or overlays, which go through the leaf primitives of
//! `hrust_rt` with the same permission checks as `hrust run`:
//!
//! - `fs`: every function the VM provides checks its paths (`--allow-read`,
//!   `--allow-write`), and so do `File::open` / `create`, `read_dir`,
//!   `metadata` (`std::path` is std's: `Path::exists` & co. are not checked);
//! - `env`: `var` and `vars` see only the variables `--allow-env` grants;
//! - `env`: `args()` starts with the script path, `vars()` is sorted (as in the VM);
//! - `time`: `Instant` / `SystemTime` on the virtual clock without `--allow-time`;
//! - `thread::sleep`: moves the virtual clock without `--allow-time`;
//! - `process` and `net`: the `std_process` / `std_net` batteries (`--allow-run`,
//!   `--allow-net`), `process::exit` is std's.
//!
//! Naming a gated module without its flag is rejected by `hrust check` (H013),
//! run with the same flags before cargo, so these wrappers only check paths,
//! hosts and programs.

pub use ::std::*;

#[path = "std_process.hrs"]
mod process_battery;

#[path = "std_net.hrs"]
mod net_battery;

pub mod process {
    pub use crate::process_battery::*;
    pub fn exit(code: i32) -> ! {
        hrust_rt::close_processes();
        ::std::process::exit(code)
    }
}

pub mod net {
    pub use crate::net_battery::*;
}

pub mod fs {
    pub use ::std::fs::*;
    use ::std::io;
    use ::std::path::{Path, PathBuf};

    fn readable<P: AsRef<Path>>(p: P) -> io::Result<PathBuf> {
        hrust_rt::check_read(&p.as_ref().to_string_lossy())
    }

    fn writable<P: AsRef<Path>>(p: P) -> io::Result<PathBuf> {
        hrust_rt::check_write(&p.as_ref().to_string_lossy())
    }

    pub fn read_to_string<P: AsRef<Path>>(path: P) -> io::Result<String> {
        ::std::fs::read_to_string(readable(path)?)
    }

    pub fn read<P: AsRef<Path>>(path: P) -> io::Result<Vec<u8>> {
        ::std::fs::read(readable(path)?)
    }

    pub fn write<P: AsRef<Path>, C: AsRef<[u8]>>(path: P, contents: C) -> io::Result<()> {
        ::std::fs::write(writable(path)?, contents)
    }

    pub fn create_dir<P: AsRef<Path>>(path: P) -> io::Result<()> {
        ::std::fs::create_dir(writable(path)?)
    }

    pub fn create_dir_all<P: AsRef<Path>>(path: P) -> io::Result<()> {
        ::std::fs::create_dir_all(writable(path)?)
    }

    pub fn remove_file<P: AsRef<Path>>(path: P) -> io::Result<()> {
        ::std::fs::remove_file(writable(path)?)
    }

    pub fn remove_dir<P: AsRef<Path>>(path: P) -> io::Result<()> {
        ::std::fs::remove_dir(writable(path)?)
    }

    pub fn remove_dir_all<P: AsRef<Path>>(path: P) -> io::Result<()> {
        ::std::fs::remove_dir_all(writable(path)?)
    }

    pub fn rename<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> io::Result<()> {
        let from = writable(from)?;
        ::std::fs::rename(from, writable(to)?)
    }

    pub fn copy<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> io::Result<u64> {
        let from = readable(from)?;
        ::std::fs::copy(from, writable(to)?)
    }

    pub fn exists<P: AsRef<Path>>(path: P) -> io::Result<bool> {
        readable(path)?.try_exists()
    }

    /// The entries of a directory, opened at the path checked by `--allow-read`.
    pub fn read_dir<P: AsRef<Path>>(path: P) -> io::Result<ReadDir> {
        let inner = ::std::fs::read_dir(readable(&path)?)?;
        Ok(ReadDir { inner, original: ::std::sync::Arc::new(path.as_ref().to_path_buf()) })
    }

    #[derive(Debug)]
    pub struct ReadDir {
        inner: ::std::fs::ReadDir,
        original: ::std::sync::Arc<PathBuf>,
    }

    impl Iterator for ReadDir {
        type Item = io::Result<DirEntry>;

        fn next(&mut self) -> Option<Self::Item> {
            self.inner.next().map(|entry| entry.map(|inner| DirEntry { inner, original: self.original.clone() }))
        }
    }

    #[derive(Debug)]
    pub struct DirEntry {
        inner: ::std::fs::DirEntry,
        original: ::std::sync::Arc<PathBuf>,
    }

    impl DirEntry {
        pub fn path(&self) -> PathBuf {
            self.original.join(self.file_name())
        }

        pub fn file_name(&self) -> ::std::ffi::OsString {
            self.inner.file_name()
        }

        pub fn metadata(&self) -> io::Result<Metadata> {
            self.inner.metadata()
        }

        pub fn file_type(&self) -> io::Result<FileType> {
            self.inner.file_type()
        }
    }

    pub fn metadata<P: AsRef<Path>>(path: P) -> io::Result<Metadata> {
        ::std::fs::metadata(readable(path)?)
    }

    pub fn symlink_metadata<P: AsRef<Path>>(path: P) -> io::Result<Metadata> {
        ::std::fs::symlink_metadata(readable(path)?)
    }

    /// std's `File`, opened through the permission checks (`open`:
    /// `--allow-read`, `create`: `--allow-write`).
    pub struct File {
        inner: ::std::fs::File,
    }

    impl File {
        pub fn open<P: AsRef<Path>>(path: P) -> io::Result<File> {
            ::std::fs::File::open(readable(path)?).map(|inner| File { inner })
        }

        pub fn create<P: AsRef<Path>>(path: P) -> io::Result<File> {
            ::std::fs::File::create(writable(path)?).map(|inner| File { inner })
        }

        pub fn metadata(&self) -> io::Result<Metadata> {
            self.inner.metadata()
        }

        pub fn sync_all(&self) -> io::Result<()> {
            self.inner.sync_all()
        }
    }

    impl io::Read for File {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            io::Read::read(&mut self.inner, buf)
        }
        fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
            io::Read::read_to_end(&mut self.inner, buf)
        }
        fn read_to_string(&mut self, buf: &mut String) -> io::Result<usize> {
            io::Read::read_to_string(&mut self.inner, buf)
        }
    }

    impl io::Write for File {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            io::Write::write(&mut self.inner, buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            io::Write::flush(&mut self.inner)
        }
    }
}

pub mod env {
    pub use ::std::env::*;

    /// The script path, then the program's arguments (as in `hrust run`).
    pub fn args() -> ::std::vec::IntoIter<String> {
        hrust_rt::args().into_iter()
    }

    /// A variable, if `--allow-env` grants it (else: not present, as in `hrust run`).
    pub fn var<K: AsRef<::std::ffi::OsStr>>(key: K) -> Result<String, VarError> {
        let key = key.as_ref();
        if !hrust_rt::env_allowed(&key.to_string_lossy()) {
            return Err(VarError::NotPresent);
        }
        ::std::env::var(key)
    }

    /// The environment granted by `--allow-env`, sorted by name (as in `hrust run`).
    pub fn vars() -> ::std::vec::IntoIter<(String, String)> {
        let mut v: Vec<(String, String)> = ::std::env::vars().filter(|(k, _)| hrust_rt::env_allowed(k)).collect();
        v.sort();
        v.into_iter()
    }
}

pub mod thread {
    pub use ::std::thread::*;

    /// Without `--allow-time` the virtual clock moves and nothing waits, as in
    /// `hrust run`; with it, a real sleep.
    pub fn sleep(dur: ::std::time::Duration) {
        if hrust_rt::time_real() {
            ::std::thread::sleep(dur)
        } else {
            hrust_rt::sleep_virtual(dur.as_nanos().min(u64::MAX as u128) as u64)
        }
    }
}

pub mod time {
    //! `Instant` and `SystemTime` with std's API over std's types, read from
    //! the virtual clock without `--allow-time` (`Instant` starts at the
    //! program's start, `SystemTime` at `--epoch`) and from the real one with it.
    use ::std::fmt;
    use ::std::ops::{Add, AddAssign, Sub, SubAssign};
    use ::std::sync::OnceLock;
    pub use ::std::time::{Duration, SystemTimeError, TryFromFloatSecsError};

    fn start() -> ::std::time::Instant {
        static S: OnceLock<::std::time::Instant> = OnceLock::new();
        *S.get_or_init(::std::time::Instant::now)
    }

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Instant(::std::time::Instant);

    impl Instant {
        pub fn now() -> Instant {
            if hrust_rt::time_real() {
                Instant(::std::time::Instant::now())
            } else {
                Instant(start() + Duration::from_nanos(hrust_rt::clock()))
            }
        }
        pub fn elapsed(&self) -> Duration {
            Instant::now().0.saturating_duration_since(self.0)
        }
        pub fn duration_since(&self, earlier: Instant) -> Duration {
            self.0.saturating_duration_since(earlier.0)
        }
        pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
            self.0.checked_duration_since(earlier.0)
        }
        pub fn saturating_duration_since(&self, earlier: Instant) -> Duration {
            self.0.saturating_duration_since(earlier.0)
        }
        pub fn checked_add(&self, d: Duration) -> Option<Instant> {
            self.0.checked_add(d).map(Instant)
        }
        pub fn checked_sub(&self, d: Duration) -> Option<Instant> {
            self.0.checked_sub(d).map(Instant)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Instant;
        fn add(self, d: Duration) -> Instant {
            Instant(self.0 + d)
        }
    }
    impl Sub<Duration> for Instant {
        type Output = Instant;
        fn sub(self, d: Duration) -> Instant {
            Instant(self.0 - d)
        }
    }
    impl Sub<Instant> for Instant {
        type Output = Duration;
        fn sub(self, o: Instant) -> Duration {
            self.0.saturating_duration_since(o.0)
        }
    }
    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, d: Duration) {
            self.0 += d;
        }
    }
    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, d: Duration) {
            self.0 -= d;
        }
    }
    impl fmt::Debug for Instant {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            fmt::Debug::fmt(&self.0, f)
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct SystemTime(::std::time::SystemTime);

    pub const UNIX_EPOCH: SystemTime = SystemTime(::std::time::UNIX_EPOCH);

    impl SystemTime {
        pub const UNIX_EPOCH: SystemTime = UNIX_EPOCH;

        pub fn now() -> SystemTime {
            if hrust_rt::time_real() {
                SystemTime(::std::time::SystemTime::now())
            } else {
                let since = Duration::from_secs(hrust_rt::epoch()) + Duration::from_nanos(hrust_rt::clock());
                SystemTime(::std::time::UNIX_EPOCH + since)
            }
        }
        pub fn duration_since(&self, earlier: SystemTime) -> Result<Duration, SystemTimeError> {
            self.0.duration_since(earlier.0)
        }
        pub fn elapsed(&self) -> Result<Duration, SystemTimeError> {
            SystemTime::now().0.duration_since(self.0)
        }
        pub fn checked_add(&self, d: Duration) -> Option<SystemTime> {
            self.0.checked_add(d).map(SystemTime)
        }
        pub fn checked_sub(&self, d: Duration) -> Option<SystemTime> {
            self.0.checked_sub(d).map(SystemTime)
        }
    }

    impl Add<Duration> for SystemTime {
        type Output = SystemTime;
        fn add(self, d: Duration) -> SystemTime {
            SystemTime(self.0 + d)
        }
    }
    impl Sub<Duration> for SystemTime {
        type Output = SystemTime;
        fn sub(self, d: Duration) -> SystemTime {
            SystemTime(self.0 - d)
        }
    }
    impl AddAssign<Duration> for SystemTime {
        fn add_assign(&mut self, d: Duration) {
            self.0 += d;
        }
    }
    impl SubAssign<Duration> for SystemTime {
        fn sub_assign(&mut self, d: Duration) {
            self.0 -= d;
        }
    }
    impl fmt::Debug for SystemTime {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            fmt::Debug::fmt(&self.0, f)
        }
    }
}
