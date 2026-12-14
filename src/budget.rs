//! The time budget of one compilation (`Engine::compile_timeout`): the checker
//! and the borrow checker test it as they go, so a hostile source cannot hold
//! the host's thread for long. Thread-local: one compilation per thread.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::diag::{Diag, Pos};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static LIMIT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static TRIPPED: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` (a compilation) with at most `limit` of wall time.
pub fn with<T>(limit: Option<Duration>, f: impl FnOnce() -> T) -> T {
    let saved = (DEADLINE.get(), LIMIT.get(), TRIPPED.get());
    DEADLINE.set(limit.map(|l| Instant::now() + l));
    LIMIT.set(limit.unwrap_or_default());
    TRIPPED.set(false);
    let r = f();
    DEADLINE.set(saved.0);
    LIMIT.set(saved.1);
    TRIPPED.set(saved.2);
    r
}

/// Whether the budget is spent (stays true for the rest of the compilation).
pub fn exceeded() -> bool {
    if TRIPPED.get() {
        return true;
    }
    match DEADLINE.get() {
        Some(d) if Instant::now() >= d => {
            TRIPPED.set(true);
            true
        }
        _ => false,
    }
}

/// The error of a spent budget.
pub fn error(pos: Pos) -> Diag {
    Diag::new("H030", format!("compilation took longer than its limit ({} ms)", LIMIT.get().as_millis()), pos)
}
