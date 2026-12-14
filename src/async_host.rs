//! The VM worker owns its stack and fibers. The executor owns all host futures.
//! Only owned host values cross between them.

use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use crate::bytecode::Program;
use crate::engine::{panic_message, vm_panic, HostValue};
use crate::vm::{Limits, Trap, TrapKind, VResult, Vm};
use crate::Outcome;

type ResultValue = Result<HostValue, String>;
pub(crate) type HostFuture = Pin<Box<dyn Future<Output = ResultValue> + Send>>;
pub(crate) type AsyncBody = dyn Fn(Vec<HostValue>) -> HostFuture + Send + Sync;
type Reply = Result<ResultValue, String>;

pub(crate) type SleepFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub(crate) type SleepBody = dyn Fn(Duration) -> SleepFuture + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct Settings {
    pub(crate) timer: Option<Arc<SleepBody>>,
    pub(crate) virtual_sleep: bool,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("AsyncSettings").field("custom_timer", &self.timer.is_some()).field("virtual_sleep", &self.virtual_sleep).finish()
    }
}

struct Request {
    fiber: u32,
    start: Box<dyn FnOnce() -> HostFuture + Send>,
}

#[derive(Default)]
struct State {
    requests: Vec<Request>,
    replies: HashMap<u32, Option<Reply>>,
    revision: u64,
    waker: Option<Waker>,
    outcome: Option<Outcome>,
}

#[derive(Default)]
pub(crate) struct Bridge {
    state: Mutex<State>,
    changed: Condvar,
    cancelled: AtomicBool,
    settings: Settings,
}

impl Bridge {
    pub(crate) fn uses_timer(&self) -> bool {
        !self.settings.virtual_sleep
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn waiting(&self, fiber: u32) -> bool {
        matches!(self.state.lock().unwrap().replies.get(&fiber), Some(None))
    }

    pub(crate) fn revision(&self) -> u64 {
        self.state.lock().unwrap().revision
    }

    /// Wait only after the scheduler runs its other fibers. Checking the
    /// revision closes the race between that turn and going to sleep.
    pub(crate) fn wait_for_change(&self, revision: u64, fiber: u32, deadline: Option<Instant>) -> bool {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.revision != revision || matches!(state.replies.get(&fiber), Some(Some(_))) {
                return true;
            }
            if self.cancelled() || !state.replies.values().any(Option::is_none) {
                return false;
            }
            state = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return false;
                    }
                    self.changed.wait_timeout(state, remaining).unwrap().0
                }
                None => self.changed.wait(state).unwrap(),
            };
        }
    }

    fn take_reply(&self, fiber: u32) -> Option<Poll<Reply>> {
        let mut state = self.state.lock().unwrap();
        match state.replies.get_mut(&fiber)?.take() {
            Some(reply) => {
                state.replies.remove(&fiber);
                Some(Poll::Ready(reply))
            }
            None => Some(Poll::Pending),
        }
    }

    fn send(&self, request: Request) {
        let waker = {
            let mut state = self.state.lock().unwrap();
            state.replies.insert(request.fiber, None);
            state.requests.push(request);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn finish(&self, outcome: Outcome) {
        let waker = {
            let mut state = self.state.lock().unwrap();
            state.outcome = Some(outcome);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// The bytecode retries a parked native instruction. Take its reply before
/// touching arguments or fuel again.
pub(crate) fn reply(vm: &Vm) -> Option<VResult<ResultValue>> {
    Some(match vm.async_calls.as_ref()?.take_reply(vm.current)? {
        Poll::Ready(result) => result.map_err(Trap::internal),
        Poll::Pending => Err(Trap { kind: TrapKind::Block, pos: None }),
    })
}

pub(crate) fn invoke(vm: &mut Vm, start: impl FnOnce() -> HostFuture + Send + 'static) -> VResult<ResultValue> {
    let Some(bridge) = vm.async_calls.clone() else {
        return Ok(Err("async host functions require Engine::run_async".into()));
    };
    let fiber = vm.current;
    bridge.send(Request { fiber, start: Box::new(start) });
    // Top-level bytecode parks at this instruction; native callbacks keep
    // their stack on the worker, giving other fibers a turn while waiting.
    vm.block_on(&|_| !bridge.waiting(fiber))?;
    reply(vm).ok_or_else(|| Trap::internal("async host call has no reply"))?
}

/// Advance the logical clock when the real timer finishes. Sleeping itself
/// spends no fuel, even when the caller resumes after several executor polls.
pub(crate) fn sleep(vm: &mut Vm, duration: Duration) -> VResult<()> {
    let fiber = vm.current as usize;
    let result = if let Some(reply) = reply(vm) {
        reply?
    } else {
        let timer = vm.async_calls.as_ref().and_then(|bridge| bridge.settings.timer.clone());
        vm.fibers[fiber].wake_at = vm.clock.saturating_add(duration.as_nanos() as u64);
        invoke(vm, move || {
            Box::pin(async move {
                match timer {
                    Some(timer) => timer(duration).await,
                    None => default_timer(duration).await?,
                }
                Ok(HostValue::Unit)
            })
        })?
    };
    result.map_err(Trap::panic)?;
    vm.clock = vm.clock.max(vm.fibers[fiber].wake_at);
    Ok(())
}

#[cfg(feature = "tokio-timer")]
async fn default_timer(duration: Duration) -> Result<(), String> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err("async sleep needs a Tokio runtime with time enabled or an Engine::async_sleep timer".into());
    }
    tokio::time::sleep(duration).await;
    Ok(())
}

#[cfg(not(feature = "tokio-timer"))]
async fn default_timer(_duration: Duration) -> Result<(), String> {
    Err("async sleep needs the tokio-timer feature or an Engine::async_sleep timer".into())
}

struct CancelOnDrop(Arc<Bridge>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let _state = self.0.state.lock().unwrap();
        self.0.cancelled.store(true, Ordering::Release);
        self.0.changed.notify_one();
    }
}

pub(crate) async fn run(program: Arc<Program>, limits: Limits, settings: Settings) -> Outcome {
    let bridge = Arc::new(Bridge { settings, ..Bridge::default() });
    let _cancel = CancelOnDrop(bridge.clone());
    let worker = bridge.clone();
    // A worker keeps native continuations such as iterator callbacks intact
    // across suspension. It also keeps VM memory accounting thread-local.
    if let Err(error) = std::thread::Builder::new().name("hrust-vm".into()).stack_size(64 << 20).spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut vm = Vm::new(&program, &limits, crate::sink(true));
            vm.capture_err = true;
            vm.async_calls = Some(worker.clone());
            let result = vm.run_main();
            crate::finish(vm, result, &limits)
        }))
        .unwrap_or_else(|panic| vm_panic(panic_message(&panic)));
        worker.finish(outcome);
    }) {
        return vm_panic(format!("cannot start VM worker: {error}"));
    }

    let mut pending = Vec::<(u32, HostFuture)>::new();
    poll_fn(|cx| {
        let requests = {
            let mut state = bridge.state.lock().unwrap();
            if let Some(outcome) = state.outcome.take() {
                return Poll::Ready(outcome);
            }
            state.waker = Some(cx.waker().clone());
            std::mem::take(&mut state.requests)
        };
        pending.extend(requests.into_iter().map(|Request { fiber, start }| {
            let future: HostFuture = Box::pin(async move { start().await });
            (fiber, future)
        }));
        pending.retain_mut(|(fiber, future)| {
            let reply = match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                Ok(Poll::Pending) => return true,
                Ok(Poll::Ready(result)) => Ok(result),
                Err(panic) => Err(format!("async host function panicked: {}", panic_message(&panic))),
            };
            let mut state = bridge.state.lock().unwrap();
            state.replies.insert(*fiber, Some(reply));
            state.revision = state.revision.wrapping_add(1);
            bridge.changed.notify_one();
            false
        });
        Poll::Pending
    })
    .await
}
