//! A ceiling on how many async runs compute at the same time.
//!
//! Every run keeps its own worker thread, so its frames and native
//! callbacks stay in place while it waits. A pool decides which of those
//! workers may execute: a run holds a turn while it computes, passes it on
//! after a quantum of steps when others are waiting, and gives it up while it
//! sleeps, awaits the host or blocks in the operating system.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// Default number of steps between two chances to pass the turn on.
pub const DEFAULT_QUANTUM: u64 = 1_000_000;

/// Limits how many [`Engine::run_async`](crate::engine::Engine::run_async)
/// runs compute at once. Clones share the same turns: give one pool to every
/// engine that should stay under a common ceiling.
///
/// ```
/// use hrust::engine::{CpuPool, Engine};
///
/// // At most two scripts compute at once, whatever the number of runs.
/// let pool = CpuPool::new(2).quantum(200_000);
/// let mut engine = Engine::new();
/// engine.cpu_pool(&pool);
/// ```
#[derive(Clone, Debug)]
pub struct CpuPool {
    turns: Arc<Turns>,
    quantum: u64,
}

#[derive(Debug)]
struct Turns {
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    free: usize,
    queue: VecDeque<Arc<Waiter>>,
}

#[derive(Debug, Default)]
struct Waiter {
    granted: AtomicBool,
    wake: Condvar,
}

impl CpuPool {
    /// A pool where at most `turns` scripts compute at the same time.
    ///
    /// # Panics
    ///
    /// If `turns` is zero.
    pub fn new(turns: usize) -> CpuPool {
        assert!(turns > 0, "a CPU pool needs at least one turn");
        CpuPool { turns: Arc::new(Turns { state: Mutex::new(State { free: turns, queue: VecDeque::new() }) }), quantum: DEFAULT_QUANTUM }
    }

    /// Fuel steps a script may take before it lets a waiting script compute
    /// (default 1 000 000). It is checked at the same points as the wall-time
    /// limit, so one long built-in call can overrun it.
    pub fn quantum(mut self, steps: u64) -> CpuPool {
        self.quantum = steps.max(1);
        self
    }

    /// Wake every queued run so a cancelled one leaves the queue.
    pub(crate) fn recheck(&self) {
        let state = self.turns.state.lock().unwrap();
        for waiter in &state.queue {
            waiter.wake.notify_one();
        }
    }
}

impl State {
    fn hand_over(&mut self) {
        match self.queue.pop_front() {
            Some(next) => {
                next.granted.store(true, Ordering::Relaxed);
                next.wake.notify_one();
            }
            None => self.free += 1,
        }
    }
}

/// One run's claim on a pool. Dropping it returns the turn.
pub(crate) struct Turn {
    pool: CpuPool,
    held: bool,
    /// Pass the turn on once the remaining fuel falls to this level.
    until: u64,
}

impl Turn {
    pub(crate) fn new(pool: CpuPool) -> Turn {
        Turn { pool, held: false, until: 0 }
    }

    pub(crate) fn expired(&self, fuel: u64) -> bool {
        fuel <= self.until
    }

    /// Wait for a turn, first come first served. False if `stop` or the
    /// deadline ended the wait: the run then has no turn.
    pub(crate) fn acquire(&mut self, fuel: u64, deadline: Option<Instant>, stop: &dyn Fn() -> bool) -> bool {
        if !self.held {
            let mut state = self.pool.turns.state.lock().unwrap();
            if state.free > 0 {
                state.free -= 1;
                self.held = true;
            } else {
                let waiter = Arc::new(Waiter::default());
                state.queue.push_back(waiter.clone());
                self.held = wait(state, &waiter, deadline, stop);
            }
        }
        self.until = fuel.saturating_sub(self.pool.quantum);
        self.held
    }

    /// End of a quantum: go to the back of the queue if anyone is in it.
    pub(crate) fn pass(&mut self, fuel: u64, deadline: Option<Instant>, stop: &dyn Fn() -> bool) -> bool {
        let mut state = self.pool.turns.state.lock().unwrap();
        if !state.queue.is_empty() {
            let waiter = Arc::new(Waiter::default());
            state.queue.push_back(waiter.clone());
            state.hand_over();
            self.held = wait(state, &waiter, deadline, stop);
        }
        self.until = fuel.saturating_sub(self.pool.quantum);
        self.held
    }

    pub(crate) fn release(&mut self) {
        if std::mem::take(&mut self.held) {
            self.pool.turns.state.lock().unwrap().hand_over();
        }
    }
}

fn wait(mut state: std::sync::MutexGuard<State>, waiter: &Arc<Waiter>, deadline: Option<Instant>, stop: &dyn Fn() -> bool) -> bool {
    loop {
        if waiter.granted.load(Ordering::Relaxed) {
            return true;
        }
        let now = Instant::now();
        if stop() || deadline.is_some_and(|deadline| deadline <= now) {
            state.queue.retain(|queued| !Arc::ptr_eq(queued, waiter));
            return false;
        }
        state = match deadline {
            Some(deadline) => waiter.wake.wait_timeout(state, deadline - now).unwrap().0,
            None => waiter.wake.wait(state).unwrap(),
        };
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const NEVER: &dyn Fn() -> bool = &|| false;

    fn free(pool: &CpuPool) -> (usize, usize) {
        let state = pool.turns.state.lock().unwrap();
        (state.free, state.queue.len())
    }

    #[test]
    fn a_turn_comes_back_on_release_and_on_drop() {
        let pool = CpuPool::new(1);
        let mut a = Turn::new(pool.clone());
        assert!(a.acquire(10, None, NEVER));
        assert_eq!(free(&pool), (0, 0));
        a.release();
        a.release();
        assert_eq!(free(&pool), (1, 0));
        assert!(a.acquire(10, None, NEVER));
        drop(a);
        assert_eq!(free(&pool), (1, 0));
    }

    #[test]
    fn a_wait_that_ends_early_leaves_the_queue() {
        let pool = CpuPool::new(1);
        let mut a = Turn::new(pool.clone());
        assert!(a.acquire(10, None, NEVER));
        let mut b = Turn::new(pool.clone());
        assert!(!b.acquire(10, Some(Instant::now() + Duration::from_millis(10)), NEVER));
        assert!(!b.acquire(10, None, &|| true));
        assert_eq!(free(&pool), (0, 0));
        drop(b);
        drop(a);
        assert_eq!(free(&pool), (1, 0));
    }

    #[test]
    fn an_expired_turn_goes_to_the_next_in_the_queue() {
        let pool = CpuPool::new(1).quantum(5);
        let mut a = Turn::new(pool.clone());
        assert!(a.acquire(100, None, NEVER));
        assert!(!a.expired(96) && a.expired(95));
        assert!(a.pass(95, None, NEVER), "nobody waits: the turn stays");
        let order = Arc::new(Mutex::new(vec![]));
        let (shared, seen) = (pool.clone(), order.clone());
        let other = std::thread::spawn(move || {
            let mut b = Turn::new(shared);
            assert!(b.acquire(100, None, NEVER));
            seen.lock().unwrap().push("b");
        });
        while free(&pool).1 == 0 {
            std::thread::yield_now();
        }
        assert!(a.pass(90, None, NEVER));
        order.lock().unwrap().push("a");
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["b", "a"]);
        drop(a);
        assert_eq!(free(&pool), (1, 0));
    }
}
