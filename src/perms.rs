//! Permissions (capabilities) granted to a program, Deno-style. Everything is
//! off by default; `check` rejects programs that use a capability they were
//! not granted (H013) and the VM checks paths on every call.

use std::path::{Component, Path, PathBuf};

/// What a program does with a path: `--allow-read` or `--allow-write` grants it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

#[derive(Clone, Debug, Default)]
pub struct Permissions {
    /// `None` = denied; `Some([])` = any path; otherwise allowed roots
    pub read: Option<Vec<PathBuf>>,
    /// `None` = denied; `Some([])` = any path; otherwise allowed roots
    pub write: Option<Vec<PathBuf>>,
    /// `None` = denied; `Some([])` = any host
    pub net: Option<Vec<String>>,
    /// `None` = denied; `Some([])` = any program; otherwise allowed program names
    pub run: Option<Vec<String>>,
    /// `None` = denied; `Some([])` = every variable; otherwise allowed names
    pub env: Option<Vec<String>>,
    /// real clock; without it `Instant` runs on the deterministic virtual clock
    pub time: bool,
    /// virtual `SystemTime` start (seconds since the Unix epoch) without --allow-time
    pub epoch: u64,
    /// program arguments (`std::env::args`), the script path first
    pub args: Vec<String>,
}

/// Make a path absolute and remove `.` / `..` lexically (the file need not exist).
pub fn normalize(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p) };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Add an item to a grant list, unless it already grants everything.
fn add<T>(slot: &mut Option<Vec<T>>, item: T) {
    match slot {
        Some(list) if list.is_empty() => {}
        Some(list) => list.push(item),
        None => *slot = Some(vec![item]),
    }
}

/// `p` (absolute, without `.` and `..`) with the symlinks of its longest
/// existing prefix resolved and the missing components appended. `None` for a
/// dangling symlink: the OS would create its target, which may lie anywhere.
fn resolve(p: &Path) -> Option<PathBuf> {
    let mut existing = p.to_path_buf();
    let mut missing = Vec::new();
    loop {
        if let Ok(real) = existing.canonicalize() {
            let mut out = real;
            for c in missing.iter().rev() {
                out.push(c);
            }
            return Some(out);
        }
        if existing.symlink_metadata().is_ok() {
            // exists but cannot be resolved: a dangling link (or a loop)
            return None;
        }
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => return Some(p.to_path_buf()),
        }
    }
}

impl Permissions {
    /// Everything denied (the default).
    pub fn new() -> Permissions {
        Permissions::default()
    }

    /// The permissions of command-line flags (`--allow-read=data`, `-A`, ...);
    /// an error names the first flag that is not a permission or is invalid.
    pub fn from_flags<I: IntoIterator<Item = S>, S: AsRef<str>>(flags: I) -> Result<Permissions, String> {
        let mut p = Permissions::default();
        for flag in flags {
            let flag = flag.as_ref();
            if !p.parse_flag(flag)? {
                return Err(format!("`{}` is not a permission flag", flag));
            }
        }
        Ok(p)
    }

    /// Read files under `root` (repeatable).
    pub fn allow_read(mut self, root: impl Into<PathBuf>) -> Permissions {
        add(&mut self.read, root.into());
        self
    }

    /// Read any file.
    pub fn allow_read_anywhere(mut self) -> Permissions {
        self.read = Some(vec![]);
        self
    }

    /// Write, create and remove files under `root` (repeatable).
    pub fn allow_write(mut self, root: impl Into<PathBuf>) -> Permissions {
        add(&mut self.write, root.into());
        self
    }

    /// Write, create and remove any file.
    pub fn allow_write_anywhere(mut self) -> Permissions {
        self.write = Some(vec![]);
        self
    }

    /// Connect to `host` or `host:port` (repeatable).
    pub fn allow_net(mut self, host: impl Into<String>) -> Permissions {
        add(&mut self.net, host.into());
        self
    }

    /// Connect to any host.
    pub fn allow_net_anywhere(mut self) -> Permissions {
        self.net = Some(vec![]);
        self
    }

    /// Run the program `name` (a name or a path; repeatable).
    pub fn allow_run(mut self, name: impl Into<String>) -> Permissions {
        add(&mut self.run, name.into());
        self
    }

    /// Run any program. Child processes are outside the sandbox.
    pub fn allow_run_anything(mut self) -> Permissions {
        self.run = Some(vec![]);
        self
    }

    /// Read the environment variable `name` (repeatable).
    pub fn allow_env(mut self, name: impl Into<String>) -> Permissions {
        add(&mut self.env, name.into());
        self
    }

    /// Read every environment variable.
    pub fn allow_env_all(mut self) -> Permissions {
        self.env = Some(vec![]);
        self
    }

    /// The real clock (without it, `Instant` and `SystemTime` are virtual).
    pub fn allow_time(mut self) -> Permissions {
        self.time = true;
        self
    }

    /// Everything granted (`--allow-all`).
    pub fn all() -> Permissions {
        Permissions {
            read: Some(vec![]),
            write: Some(vec![]),
            net: Some(vec![]),
            run: Some(vec![]),
            env: Some(vec![]),
            time: true,
            epoch: 0,
            args: vec![],
        }
    }

    /// Whether any file access is granted (`std::fs` passes `check`).
    pub fn any_fs(&self) -> bool {
        self.read.is_some() || self.write.is_some()
    }

    /// Resolve `path` and check it lies under a root granted for `access`.
    pub fn check_path(&self, path: &str, access: Access) -> Result<PathBuf, String> {
        let (roots, flag) = match access {
            Access::Read => (&self.read, "--allow-read"),
            Access::Write => (&self.write, "--allow-write"),
        };
        let roots = match roots {
            None => return Err(format!("hrust: path \"{}\" requires {}", path, flag)),
            Some(r) => r,
        };
        let p = normalize(Path::new(path));
        if roots.is_empty() {
            return Ok(p);
        }
        // the file the OS would reach: symlinks of every existing prefix
        // followed, so neither a link nor a directory created under one can
        // leave the root
        if let Some(real) = resolve(&p) {
            for r in roots {
                if let Some(root_real) = resolve(&normalize(r)) {
                    if real.starts_with(&root_real) {
                        return Ok(p);
                    }
                }
            }
        }
        let allowed: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
        Err(format!("hrust: path \"{}\" is outside {}=\"{}\"", path, flag, allowed.join(",")))
    }

    /// Whether the variable `name` may be read (`--allow-env[=NAME,..]`).
    pub fn check_env(&self, name: &str) -> bool {
        match &self.env {
            None => false,
            Some(list) => list.is_empty() || list.iter().any(|x| x == name),
        }
    }

    /// Check that `program` may be run (`--allow-run[=NAME,..]`): an allowed
    /// name matches the program as given or its file name.
    pub fn check_run(&self, program: &str) -> Result<(), String> {
        let list = match &self.run {
            None => return Err(format!("hrust: running \"{}\" requires --allow-run", program)),
            Some(l) => l,
        };
        if list.is_empty() {
            return Ok(());
        }
        let base = Path::new(program).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        if list.iter().any(|x| x == program || *x == base) {
            return Ok(());
        }
        Err(format!("hrust: program \"{}\" is outside --allow-run=\"{}\"", program, list.join(",")))
    }

    /// Check that `host:port` may be connected to (`--allow-net[=HOST[:PORT],..]`).
    pub fn check_host(&self, host: &str, port: u16) -> Result<(), String> {
        let list = match &self.net {
            None => return Err(format!("hrust: connecting to \"{}:{}\" requires --allow-net", host, port)),
            Some(l) => l,
        };
        if list.is_empty() {
            return Ok(());
        }
        let h = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let hp = format!("{}:{}", h, port);
        if list.iter().any(|x| {
            let x = x.to_ascii_lowercase();
            x == h || x == hp
        }) {
            return Ok(());
        }
        Err(format!("hrust: host \"{}:{}\" is outside --allow-net=\"{}\"", host, port, list.join(",")))
    }

    /// The permissions as command-line flags, one value per flag, so that
    /// [`Permissions::parse_flag`] on each gives them back (the format of
    /// `HRUST_GRANT`, the grant of a program compiled with hrust-std). `args`
    /// are not included.
    pub fn to_flags(&self) -> Vec<String> {
        fn list<T: std::fmt::Display>(out: &mut Vec<String>, flag: &str, l: &Option<Vec<T>>) {
            match l {
                None => {}
                Some(v) if v.is_empty() => out.push(flag.to_string()),
                Some(v) => out.extend(v.iter().map(|x| format!("{}={}", flag, x))),
            }
        }
        let mut out = Vec::new();
        let paths =
            |l: &Option<Vec<PathBuf>>| -> Option<Vec<String>> { l.as_ref().map(|v| v.iter().map(|p| p.display().to_string()).collect()) };
        list(&mut out, "--allow-read", &paths(&self.read));
        list(&mut out, "--allow-write", &paths(&self.write));
        list(&mut out, "--allow-net", &self.net);
        list(&mut out, "--allow-run", &self.run);
        list(&mut out, "--allow-env", &self.env);
        if self.time {
            out.push("--allow-time".to_string());
        }
        if self.epoch != 0 {
            out.push(format!("--epoch={}", self.epoch));
        }
        out
    }

    /// Parse one command-line flag; returns false if it is not a permission flag.
    #[allow(clippy::redundant_closure)] // `PathBuf::from` is not general over the lifetime
    pub fn parse_flag(&mut self, flag: &str) -> Result<bool, String> {
        let (name, value) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (flag, None),
        };
        // a flag without a value grants everything; values add to a list
        fn grant<T>(slot: &mut Option<Vec<T>>, value: Option<&str>, item: impl Fn(&str) -> T) -> Result<(), String> {
            match value {
                None => *slot = Some(vec![]),
                Some(v) => {
                    let values: Vec<T> = v.split(',').filter(|s| !s.is_empty()).map(&item).collect();
                    if values.is_empty() {
                        // `--allow-read=$DIR` with an empty variable must not grant everything
                        return Err("an empty value; to grant everything, give the flag without `=`".to_string());
                    }
                    if !matches!(slot, Some(list) if list.is_empty()) {
                        slot.get_or_insert_with(Vec::new).extend(values);
                    }
                }
            }
            Ok(())
        }
        match name {
            "--allow-read" => grant(&mut self.read, value, |s| PathBuf::from(s)).map_err(|e| format!("--allow-read: {}", e))?,
            "--allow-write" => grant(&mut self.write, value, |s| PathBuf::from(s)).map_err(|e| format!("--allow-write: {}", e))?,
            "--allow-net" => grant(&mut self.net, value, |s| s.to_string()).map_err(|e| format!("--allow-net: {}", e))?,
            "--allow-run" => grant(&mut self.run, value, |s| s.to_string()).map_err(|e| format!("--allow-run: {}", e))?,
            "--allow-env" => grant(&mut self.env, value, |s| s.to_string()).map_err(|e| format!("--allow-env: {}", e))?,
            "--allow-time" => self.time = true,
            "--epoch" => {
                self.epoch = value.and_then(|v| v.parse().ok()).ok_or("--epoch needs seconds since 1970")?;
            }
            "--allow-all" | "-A" => {
                let args = std::mem::take(&mut self.args);
                *self = Permissions::all();
                self.args = args;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
