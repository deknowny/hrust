//! Permissions (capabilities) granted to a program, Deno-style. Everything is
//! off by default; `check` rejects programs that use a capability they were
//! not granted (H013) and the VM checks paths on every call.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Permissions {
    /// `None` = denied; `Some([])` = any path; otherwise allowed roots
    pub fs: Option<Vec<PathBuf>>,
    /// `None` = denied; `Some([])` = any host
    pub net: Option<Vec<String>>,
    /// `None` = denied; `Some([])` = any program; otherwise allowed program names
    pub run: Option<Vec<String>>,
    pub env: bool,
    /// real clock; without it `Instant` runs on the deterministic virtual clock
    pub time: bool,
    pub threads: bool,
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
    pub fn all() -> Permissions {
        Permissions {
            fs: Some(vec![]),
            net: Some(vec![]),
            run: Some(vec![]),
            env: true,
            time: true,
            threads: false,
            epoch: 0,
            args: vec![],
        }
    }

    /// Resolve `path` and check it lies under an allowed root.
    pub fn check_path(&self, path: &str) -> Result<PathBuf, String> {
        let roots = match &self.fs {
            None => return Err(format!("hrust: path \"{}\" requires --allow-fs", path)),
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
        Err(format!("hrust: path \"{}\" is outside --allow-fs=\"{}\"", path, allowed.join(",")))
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
        let fs: Option<Vec<String>> = self.fs.as_ref().map(|v| v.iter().map(|p| p.display().to_string()).collect());
        list(&mut out, "--allow-fs", &fs);
        list(&mut out, "--allow-net", &self.net);
        list(&mut out, "--allow-run", &self.run);
        if self.env {
            out.push("--allow-env".to_string());
        }
        if self.time {
            out.push("--allow-time".to_string());
        }
        if self.epoch != 0 {
            out.push(format!("--epoch={}", self.epoch));
        }
        out
    }

    /// Parse one command-line flag; returns false if it is not a permission flag.
    pub fn parse_flag(&mut self, flag: &str) -> Result<bool, String> {
        let (name, value) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (flag, None),
        };
        // `--allow-fs=$DIR` with an empty variable must not grant everything
        if matches!(name, "--allow-fs" | "--allow-net" | "--allow-run") && value.is_some_and(|v| v.split(',').all(str::is_empty)) {
            return Err(format!("{}: an empty value; to grant everything, give the flag without `=`", name));
        }
        match name {
            "--allow-fs" => {
                let list = self.fs.get_or_insert_with(Vec::new);
                if let Some(v) = value {
                    for p in v.split(',').filter(|s| !s.is_empty()) {
                        list.push(PathBuf::from(p));
                    }
                } else {
                    list.clear();
                    self.fs = Some(vec![]);
                }
            }
            "--allow-net" => {
                let list = self.net.get_or_insert_with(Vec::new);
                if let Some(v) = value {
                    list.extend(v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()));
                }
            }
            "--allow-run" => {
                let list = self.run.get_or_insert_with(Vec::new);
                match value {
                    Some(v) => list.extend(v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string())),
                    None => list.clear(),
                }
            }
            "--allow-env" => self.env = true,
            "--allow-time" => self.time = true,
            "--allow-threads" => {
                return Err("--allow-threads is not supported in v0: threads run as deterministic fibers without it".to_string())
            }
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
