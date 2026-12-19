//! Whether a single-thread Tokio runtime has run out of work (REF-030, Q-2023): the capture replay's step boundary
//! waits for it on the embedded server's runtime and on the client's network thread, in place of a wait in real time.

use std::{
    fmt,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::runtime::Handle;

/// The runtime thread's parks, counted by its `on_thread_park` hook, and the quiet rounds' marker tasks.
#[derive(Default)]
pub(crate) struct Parks {
    state: Mutex<ParkState>,
    changed: Condvar,
}

impl fmt::Debug for Parks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Parks").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct ParkState {
    parks: u64,
    /// The last quiet round's token, and the park count when its task ran.
    ran: Option<(u64, u64)>,
    tokens: u64,
}

impl Parks {
    fn lock(&self) -> MutexGuard<'_, ParkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runtime's `on_thread_park` hook: it has no task to run and is about to wait for its sockets and timers.
    pub(crate) fn parked(&self) {
        self.lock().parks += 1;
        self.changed.notify_all();
    }

    /// One quiet round: a task spawned on `handle`'s runtime now has run, and the runtime parked after it, within
    /// `wait`. Parking polls the runtime's sockets and fires its due timers, and the next round runs what that woke.
    /// False when the runtime did not park in time (it stopped, or it is still busy).
    pub(crate) fn round(self: &Arc<Self>, handle: &Handle, wait: Duration) -> bool {
        let token = {
            let mut state = self.lock();
            state.tokens += 1;
            state.tokens
        };
        let parks = Arc::clone(self);
        drop(handle.spawn(async move { parks.ran(token) }));
        let state = self.lock();
        let (state, timeout) = self
            .changed
            .wait_timeout_while(
                state,
                wait,
                |state| !matches!(state.ran, Some((ran, at)) if ran == token && state.parks > at),
            )
            .unwrap_or_else(PoisonError::into_inner);
        drop(state);
        !timeout.timed_out()
    }

    fn ran(&self, token: u64) {
        let mut state = self.lock();
        state.ran = Some((token, state.parks));
        self.changed.notify_all();
    }
}
