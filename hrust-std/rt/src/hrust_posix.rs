//! POSIX process calls missing from `std::process::Child`.

use std::ffi::c_int;
use std::io;
use std::process::Child;

unsafe extern "C" {
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn killpg(group: c_int, signal: c_int) -> c_int;
}

fn child_pid(child: &Child) -> io::Result<c_int> {
    c_int::try_from(child.id()).ok().filter(|&pid| pid > 1).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid child PID"))
}

fn retry(mut call: impl FnMut() -> c_int) -> io::Result<()> {
    loop {
        if call() == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub(super) fn signal(child: &Child, name: u8, group: bool) -> io::Result<()> {
    let signal = match name {
        0 => 1,  // SIGHUP
        1 => 2,  // SIGINT
        2 => 15, // SIGTERM
        3 => 9,  // SIGKILL
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown signal")),
    };
    let pid = child_pid(child)?;
    // SAFETY: Both functions take pid_t and int by value. `child_pid` excludes
    // the special PID values. The caller holds an unreaped child and checks
    // that a requested group was created with the child's PID before exec.
    retry(|| unsafe {
        if group {
            killpg(pid, signal)
        } else {
            kill(pid, signal)
        }
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod wait {
    use super::{c_int, child_pid, io, retry, Child};
    use std::ffi::c_uint;

    #[repr(C)]
    enum IdType {
        Pid = 1, // P_PID in both <sys/wait.h> ABIs
    }

    const WNOHANG: c_int = 1;
    const WEXITED: c_int = 4;
    #[cfg(target_os = "linux")]
    const WNOWAIT: c_int = 0x01000000;
    #[cfg(target_os = "macos")]
    const WNOWAIT: c_int = 0x00000020;

    // libc's Linux siginfo_t is 128 bytes. On 64-bit targets the union
    // containing si_pid follows the three header ints and one padding int.
    // Align to 8 even on 32-bit targets to cover x86-64's x32 ABI.
    #[cfg(target_os = "linux")]
    #[repr(C, align(8))]
    #[derive(Default)]
    struct SigInfo {
        _header: [c_int; 3],
        #[cfg(target_pointer_width = "64")]
        _padding: c_int,
        pid: c_int,
        #[cfg(target_pointer_width = "64")]
        _rest: [c_int; 27],
        #[cfg(target_pointer_width = "32")]
        _rest: [c_int; 28],
    }

    // Darwin places si_pid directly after the three header ints. The unused
    // fields through the reserved tail occupy 88 more bytes in its 64-bit ABI.
    #[cfg(target_os = "macos")]
    #[repr(C, align(8))]
    #[derive(Default)]
    struct SigInfo {
        _header: [c_int; 3],
        pid: c_int,
        _rest: [c_int; 22],
    }

    unsafe extern "C" {
        fn waitid(id_type: IdType, id: c_uint, info: *mut SigInfo, options: c_int) -> c_int;
    }

    pub(super) fn peek(child: &Child) -> io::Result<bool> {
        let pid = child_pid(child)?;
        let mut info = SigInfo::default();
        retry(|| {
            // Some waitid implementations leave the output untouched when
            // WNOHANG finds no event. Reset si_pid on every attempt.
            info.pid = 0;
            // SAFETY: `info` is writable, with the size and alignment of
            // siginfo_t on this target. The positive id names the owned child.
            unsafe { waitid(IdType::Pid, pid as c_uint, &raw mut info, WNOHANG | WEXITED | WNOWAIT) }
        })?;
        Ok(info.pid == pid)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn peek_exit(child: &Child) -> io::Result<bool> {
    wait::peek(child)
}
