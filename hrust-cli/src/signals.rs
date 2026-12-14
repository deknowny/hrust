//! Signal handlers used by the Unix CLI's two opt-in signal modes.

use std::sync::atomic::AtomicUsize;

#[cfg(all(feature = "signals", unix))]
#[allow(unsafe_code)]
mod unix {
    use std::ffi::{c_int, c_void};
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SIGHUP: c_int = 1;
    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;

    static PENDING: AtomicUsize = AtomicUsize::new(0);
    type Handler = extern "C" fn(c_int);

    unsafe extern "C" {
        fn signal(number: c_int, handler: Handler) -> *mut c_void;
        fn _exit(status: c_int) -> !;
    }

    extern "C" fn snapshot(number: c_int) {
        if PENDING.swap(number as usize, Ordering::SeqCst) != 0 {
            // SAFETY: _exit is async-signal-safe and has no Rust cleanup.
            unsafe { _exit(130) }
        }
    }

    extern "C" fn cooperative(number: c_int) {
        PENDING.store(number as usize, Ordering::SeqCst);
    }

    fn register(numbers: &[c_int], handler: Handler) -> Result<&'static AtomicUsize, String> {
        for &number in numbers {
            // SAFETY: These are catchable signals. The handler is a static C
            // function and uses only lock-free atomics and, at most, _exit.
            // The previous handler is opaque, including SIG_DFL and SIG_ERR.
            let previous = unsafe { signal(number, handler) };
            if previous.addr() == usize::MAX {
                return Err(io::Error::last_os_error().to_string());
            }
        }
        Ok(&PENDING)
    }

    pub(super) fn install() -> Result<&'static AtomicUsize, String> {
        register(&[SIGINT, SIGTERM], snapshot)
    }

    pub(super) fn install_cooperative() -> Result<&'static AtomicUsize, String> {
        register(&[SIGHUP, SIGINT, SIGTERM], cooperative)
    }
}

pub fn install() -> Result<&'static AtomicUsize, String> {
    #[cfg(all(feature = "signals", unix))]
    return unix::install();
    #[cfg(not(all(feature = "signals", unix)))]
    Err("--snapshot-on-signal is not available in this build (use --snapshot-on-file)".into())
}

pub fn install_cooperative() -> Result<&'static AtomicUsize, String> {
    #[cfg(all(feature = "signals", unix))]
    return unix::install_cooperative();
    #[cfg(not(all(feature = "signals", unix)))]
    Err("--handle-signals is not available in this build".into())
}
