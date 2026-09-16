//! Background initial-session spawn: the completion hand-off to the main run loop, and the
//! debug-only gate that parks a worker before fork for deterministic AppKit tests.

use super::*;

#[cfg(debug_assertions)]
#[derive(Default)]
pub(super) struct InitialSessionSpawnGateState {
    blocked: bool,
    arrivals: u64,
    completions: u64,
}

#[cfg(debug_assertions)]
pub(super) fn initial_session_spawn_gate() -> &'static (
    std::sync::Mutex<InitialSessionSpawnGateState>,
    std::sync::Condvar,
) {
    static GATE: std::sync::OnceLock<(
        std::sync::Mutex<InitialSessionSpawnGateState>,
        std::sync::Condvar,
    )> = std::sync::OnceLock::new();
    GATE.get_or_init(|| {
        (
            std::sync::Mutex::new(InitialSessionSpawnGateState::default()),
            std::sync::Condvar::new(),
        )
    })
}

/// Debug-only deterministic barrier immediately before an asynchronous initial session
/// resolves its CWD and forks. A harness owns one gate at a time and Drop always releases
/// every arrived worker, including while unwinding an assertion.
#[cfg(debug_assertions)]
pub struct InitialSessionSpawnGate {
    arrival_before: u64,
    completion_before: u64,
    released: bool,
}

#[cfg(debug_assertions)]
impl InitialSessionSpawnGate {
    pub fn arm() -> Self {
        let (lock, _) = initial_session_spawn_gate();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(!state.blocked, "initial-session spawn gate already armed");
        state.blocked = true;
        Self {
            arrival_before: state.arrivals,
            completion_before: state.completions,
            released: false,
        }
    }

    pub fn wait_until_blocked(&self, timeout: std::time::Duration) -> bool {
        let (lock, condition) = initial_session_spawn_gate();
        let deadline = std::time::Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.arrivals > self.arrival_before {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let waited = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
            if waited.1.timed_out() && state.arrivals <= self.arrival_before {
                return false;
            }
        }
    }

    pub fn release(&mut self) {
        if self.released {
            return;
        }
        let (lock, condition) = initial_session_spawn_gate();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.blocked = false;
        self.released = true;
        condition.notify_all();
    }

    pub fn wait_until_completed(&self, timeout: std::time::Duration) -> bool {
        let (lock, condition) = initial_session_spawn_gate();
        let deadline = std::time::Instant::now() + timeout;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.completions > self.completion_before {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let waited = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = waited.0;
            if waited.1.timed_out() && state.completions <= self.completion_before {
                return false;
            }
        }
    }
}

#[cfg(debug_assertions)]
impl Drop for InitialSessionSpawnGate {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(debug_assertions)]
pub(super) fn wait_at_initial_session_spawn_gate() {
    let (lock, condition) = initial_session_spawn_gate();
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !state.blocked {
        return;
    }
    state.arrivals = state.arrivals.saturating_add(1);
    condition.notify_all();
    while state.blocked {
        state = condition
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

#[cfg(debug_assertions)]
pub(super) fn note_initial_session_spawn_completed() {
    let (lock, condition) = initial_session_spawn_gate();
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.completions = state.completions.saturating_add(1);
    condition.notify_all();
}

#[derive(Default)]
pub(super) struct PendingSessionCompletion {
    completed: std::sync::atomic::AtomicBool,
    callback: std::sync::Mutex<Option<PendingSessionCallback>>,
}

impl PendingSessionCompletion {
    pub(super) fn completed() -> Self {
        Self {
            completed: std::sync::atomic::AtomicBool::new(true),
            callback: std::sync::Mutex::new(None),
        }
    }

    pub(super) fn schedule(callback: PendingSessionCallback) {
        let Some(run_loop) = objc2_core_foundation::CFRunLoop::main() else {
            dispatch2::DispatchQueue::main().exec_async(move || Self::invoke(callback));
            return;
        };
        // SAFETY: Core Foundation publishes this immortal mode constant for work that
        // must also run while AppKit temporarily changes the loop's concrete mode.
        let Some(mode) = (unsafe { objc2_core_foundation::kCFRunLoopCommonModes }) else {
            dispatch2::DispatchQueue::main().exec_async(move || Self::invoke(callback));
            return;
        };
        let callback = std::sync::Mutex::new(Some(callback));
        let block = block2::RcBlock::new(move || {
            if let Some(callback) = callback
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                Self::invoke(callback);
            }
        });
        // SAFETY: `mode` is Core Foundation's own run-loop mode and `perform_block`
        // copies the block before this retained handle leaves scope.
        unsafe {
            run_loop.perform_block(Some(mode.as_ref()), Some(&block));
        }
        // `perform_block` schedules but deliberately does not wake the loop. Do both so a
        // completed shell is adopted now, not on the next 8–16 ms display turn.
        run_loop.wake_up();
    }

    pub(super) fn invoke(callback: PendingSessionCallback) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr().lock(),
                b"mt-gpu: initial session completion callback panicked\n",
            );
        }
    }

    pub(super) fn is_completed(&self) -> bool {
        self.completed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn register(&self, callback: PendingSessionCallback) {
        let mut slot = self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.completed.load(std::sync::atomic::Ordering::Acquire) {
            drop(slot);
            Self::schedule(callback);
        } else {
            debug_assert!(slot.is_none(), "completion callback registered twice");
            *slot = Some(callback);
        }
    }

    pub(super) fn complete(&self) {
        self.completed
            .store(true, std::sync::atomic::Ordering::Release);
        let callback = self
            .callback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(callback) = callback {
            Self::schedule(callback);
        }
    }
}
