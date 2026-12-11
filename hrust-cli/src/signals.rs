//! Ctrl-C / SIGTERM → snapshot request (feature `signals`). The first signal
//! sets the flag the VM polls; a second one terminates the process.

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Arc;

#[cfg(all(feature = "signals", unix))]
pub fn install() -> Result<Arc<AtomicBool>, String> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::flag;
    let f = Arc::new(AtomicBool::new(false));
    for sig in [SIGINT, SIGTERM] {
        // order matters: the conditional shutdown sees the flag set by an earlier signal
        flag::register_conditional_shutdown(sig, 130, f.clone()).map_err(|e| e.to_string())?;
        flag::register(sig, f.clone()).map_err(|e| e.to_string())?;
    }
    Ok(f)
}

#[cfg(not(all(feature = "signals", unix)))]
pub fn install() -> Result<Arc<AtomicBool>, String> {
    Err("--snapshot-on-signal is not available in this build (use --snapshot-on-file)".into())
}

#[cfg(all(feature = "signals", unix))]
pub fn install_cooperative() -> Result<Arc<AtomicUsize>, String> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    use signal_hook::flag;

    let pending = Arc::new(AtomicUsize::new(0));
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        flag::register_usize(signal, pending.clone(), signal as usize).map_err(|error| error.to_string())?;
    }
    Ok(pending)
}

#[cfg(not(all(feature = "signals", unix)))]
pub fn install_cooperative() -> Result<Arc<AtomicUsize>, String> {
    Err("--handle-signals is not available in this build".into())
}
