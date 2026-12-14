//! Native file operations for hrust's filesystem batteries.
//!
//! File locks use the standard library’s native advisory file locks. They are shared leaf operations for the VM and compiled
//! runtime; permission checks remain with those callers.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Open or create a persistent lock file without truncating it.
///
/// New files use the platform's normal `OpenOptions` permissions (on Unix,
/// `0666` filtered by the process umask). Keep the file in place after unlock:
/// deleting a locked file can let another process lock a different inode at
/// the same path.
pub fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

/// Try to acquire an advisory, nonblocking `flock` on an open lock file.
///
/// Returns `false` only when another open file description holds a conflicting
/// lock. Shared locks may coexist; an exclusive lock conflicts with all locks.
pub fn try_lock(file: &File, exclusive: bool) -> io::Result<bool> {
    let result = if exclusive { file.try_lock() } else { file.try_lock_shared() };
    match result {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Release a lock acquired with [`try_lock`].
pub fn unlock(file: &File) -> io::Result<()> {
    file.unlock()
}

/// Atomically publish `contents` at `path` using a staging file in the same
/// directory.
///
/// The staging file starts private (mode `0600` filtered by umask on Unix), is fully written and
/// `sync_all`ed before rename. On Unix,
/// the containing directory is also synced after rename so the name update is
/// durable across a crash; other platforms sync the file but may not expose a
/// portable directory-fsync operation. If that final directory sync fails,
/// this returns the error even though the rename has already published the
/// file.
///
/// Replacing an existing regular file preserves its permission bits. A new
/// file is created with mode `0600` filtered by umask on Unix, so secret
/// contents are never exposed through a permissive staging file; non-Unix
/// platforms use their standard create permissions.
/// Ownership, ACLs, extended attributes, and other metadata are not copied.
/// The final path component is not followed: replacing a symlink replaces the
/// symlink itself. The target path is not canonicalized. Rename is atomic when
/// the platform supports replacement of the destination; errors leave the old
/// destination intact and remove the staging file.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let file_name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path must name a file"))?;
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let permissions = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Some(metadata.permissions()),
        Ok(_) => None,
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };

    let (temporary_path, mut file) = create_staging_file(parent, file_name)?;
    let mut staging = StagingFile { path: temporary_path, published: false };
    file.write_all(contents)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    file.sync_all()?;
    drop(file);

    fs::rename(&staging.path, path)?;
    staging.published = true;
    sync_directory(parent)?;
    Ok(())
}

static STAGING_ID: AtomicU64 = AtomicU64::new(0);

struct StagingFile {
    path: PathBuf,
    published: bool,
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_staging_file(parent: &Path, file_name: &std::ffi::OsStr) -> io::Result<(PathBuf, File)> {
    for _ in 0..128 {
        let id = STAGING_ID.fetch_add(1, Ordering::Relaxed);
        let mut temporary_name = std::ffi::OsString::from(".");
        temporary_name.push(file_name);
        temporary_name.push(format!(".hrust-tmp-{}-{}", std::process::id(), id));
        let temporary_path = parent.join(temporary_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temporary_path) {
            Ok(file) => return Ok((temporary_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate a unique staging file"))
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[derive(Default)]
pub struct Locks(std::collections::HashMap<u64, File>);

impl Locks {
    pub fn open(&mut self, path: &Path) -> io::Result<u64> {
        let file = open_lock(path)?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        self.0.insert(token, file);
        Ok(token)
    }

    pub fn get(&self, token: u64) -> io::Result<&File> {
        self.0.get(&token).ok_or_else(unknown_lock)
    }

    pub fn close(&mut self, token: u64) -> io::Result<()> {
        self.0.remove(&token).map(|_| ()).ok_or_else(unknown_lock)
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn unknown_lock() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unknown or closed lock handle")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("hrust-fs-ops-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed),));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_lock_does_not_truncate_existing_file() {
        let directory = TestDir::new();
        let path = directory.path().join("build.lock");
        fs::write(&path, b"persistent bytes").unwrap();

        let file = open_lock(&path).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"persistent bytes");
        drop(file);
    }

    #[cfg(unix)]
    #[test]
    fn flock_allows_shared_locks_and_rejects_conflicting_exclusive_locks() {
        let directory = TestDir::new();
        let path = directory.path().join("build.lock");
        let first = open_lock(&path).unwrap();
        let second = open_lock(&path).unwrap();
        let third = open_lock(&path).unwrap();

        assert!(try_lock(&first, false).unwrap());
        assert!(try_lock(&second, false).unwrap());
        assert!(!try_lock(&third, true).unwrap());
        unlock(&first).unwrap();
        unlock(&second).unwrap();
        assert!(try_lock(&third, true).unwrap());
        assert!(!try_lock(&first, false).unwrap());
        unlock(&third).unwrap();
        assert!(try_lock(&first, true).unwrap());
        unlock(&first).unwrap();
    }

    #[test]
    fn atomic_write_replaces_contents_and_preserves_regular_file_permissions() {
        let directory = TestDir::new();
        let path = directory.path().join("published.bin");
        fs::write(&path, b"old").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        write_atomic(&path, b"new contents").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new contents");
        #[cfg(unix)]
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_creates_new_files_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDir::new();
        let path = directory.path().join("private.bin");
        write_atomic(&path, b"private contents").unwrap();
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_replaces_final_symlink_without_following_it() {
        use std::os::unix::fs::symlink;

        let directory = TestDir::new();
        let target = directory.path().join("target");
        let link = directory.path().join("link");
        fs::write(&target, b"target bytes").unwrap();
        symlink(&target, &link).unwrap();

        write_atomic(&link, b"published at link").unwrap();
        assert_eq!(fs::read(&link).unwrap(), b"published at link");
        assert_eq!(fs::read(&target).unwrap(), b"target bytes");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_file());
    }

    #[test]
    fn atomic_write_cleans_staging_file_when_rename_fails() {
        let directory = TestDir::new();
        let destination = directory.path().join("existing-directory");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("child"), b"kept").unwrap();

        assert!(write_atomic(&destination, b"cannot replace a directory").is_err());
        assert_eq!(fs::read(destination.join("child")).unwrap(), b"kept");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
}
