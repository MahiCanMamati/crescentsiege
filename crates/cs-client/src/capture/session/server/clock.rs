//! The replay server's runtime and its virtual clock (REF-030, Q-2023).
//!
//! A capture replay's embedded server keeps the replay's virtual clock, not real time. Its runtime is a single-thread
//! Tokio runtime with paused time on a thread of its own. The server's simulation (its intervals, sleeps, deadlines
//! and `Instant`s) runs on Tokio's clock, which moves only when the harness advances it; between advances the server
//! still takes its network traffic, storage replies and commands at once, at the time the clock stands at. Before a
//! client step the harness lets the server finish what reached it ([`ServerRuntime::settle`]) and then runs its
//! simulation to the step's time ([`ServerRuntime::advance_to`]), one timer tick (Tokio's millisecond) at a time,
//! settling after each, so a timer fires at its own time and what it starts (a storage read, a reply to a placed
//! player) is done before the next tick, however fast or slowly the harness runs.
//!
//! The smoke run's server ([`ServerRuntime::real`]) keeps real time.

use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

use cs_engine::assets::Result;
use tokio::runtime::{Builder, Handle, Runtime};

/// The step the clock advances by: Tokio's timer resolution, so every timer fires at its own millisecond.
const TICK: Duration = Duration::from_millis(1);

/// How far a wait outside the client's steps runs the server's clock on, each time nothing it waits for has come.
pub(in crate::capture::session) const QUANTUM: Duration = Duration::from_millis(10);

/// How long the harness waits for the server's runtime to go idle before it reports the runtime stopped.
const IDLE_WAIT: Duration = Duration::from_secs(30);

/// The rounds of [`Virtual::quiet`]: each lets the runtime poll its sockets once and run what that woke, so a reply
/// that crosses a loopback socket inside the runtime (a placed player's client answering the server) is taken too.
const QUIET_ROUNDS: usize = 3;

/// The server's work outside its runtime that the clock waits for (its storage thread, its password hashing): run on
/// the harness thread, it returns once all of it queued so far is done.
pub(in crate::capture::session) type Barrier = Box<dyn Fn() -> Result<()> + Send + Sync>;

pub(in crate::capture::session) struct ServerRuntime {
    kind: Kind,
    /// Set once the server runs; [`Self::settle`] waits for its outside work.
    barrier: Mutex<Option<Barrier>>,
}

enum Kind {
    Real { runtime: Runtime, started: Instant },
    Virtual(Virtual),
}

impl ServerRuntime {
    /// A runtime on real time, for the smoke run's server.
    pub fn real(runtime: Runtime) -> Self {
        Self {
            kind: Kind::Real {
                runtime,
                started: Instant::now(),
            },
            barrier: Mutex::new(None),
        }
    }

    /// A runtime on the replay's virtual clock (Q-2023): it stands still until the harness advances it.
    pub fn virtual_clock() -> Result<Self> {
        Ok(Self {
            kind: Kind::Virtual(Virtual::start()?),
            barrier: Mutex::new(None),
        })
    }

    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, Kind::Virtual(_))
    }

    pub fn set_barrier(&self, barrier: Barrier) {
        *lock(&self.barrier) = Some(barrier);
    }

    pub fn clear_barrier(&self) {
        let barrier = lock(&self.barrier).take();
        drop(barrier);
    }

    /// Runs `future` to completion on the server's runtime. On the virtual clock, while the future waits and the
    /// server has nothing left to do at the clock's time, the clock moves on by [`QUANTUM`] at a time, so a wait for
    /// the server's answer (or a Tokio timeout) ends at the same virtual time whatever the real time it takes.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        match &self.kind {
            Kind::Real { runtime, .. } => runtime.block_on(future),
            Kind::Virtual(clock) => self.drive(clock, future),
        }
    }

    /// Runs `future` to completion without moving the clock: for work that needs no time on the server's clock (its
    /// start-up, a marker), however long it takes in real time.
    pub fn block_on_held<F: Future>(&self, future: F) -> F::Output {
        match &self.kind {
            Kind::Real { runtime, .. } => runtime.block_on(future),
            Kind::Virtual(clock) => clock.handle.block_on(future),
        }
    }

    /// The time on the server's clock since the runtime started: virtual on the virtual clock.
    pub fn now(&self) -> Duration {
        match &self.kind {
            Kind::Real { started, .. } => started.elapsed(),
            Kind::Virtual(clock) => clock.elapsed(),
        }
    }

    /// Lets the server take what reached it and finish its work at the clock's time: its runtime runs until it has
    /// nothing to do, and its storage and password work queued so far is done. Real time: nothing to do.
    pub fn settle(&self) -> Result<()> {
        let Kind::Virtual(clock) = &self.kind else {
            return Ok(());
        };
        clock.quiet()?;
        // A storage reply may start more storage work (a read, then its commit): a second round takes that too.
        for _ in 0..2 {
            self.wait_barrier()?;
            clock.quiet()?;
        }
        Ok(())
    }

    /// Before a client step whose time on the replay's clock is `front` (Q-2023): runs the server's simulation to the
    /// same time, settling at each tick. The waits outside the client's steps ([`Self::advance_by`]) may have run the
    /// server ahead; the server's clock then stays that far ahead of the client's, so it never runs backwards.
    pub fn advance_to(&self, front: Duration) -> Result<()> {
        let Kind::Virtual(clock) = &self.kind else {
            return Ok(());
        };
        let ahead = {
            let mut ahead = lock(&clock.ahead);
            *ahead = clock.elapsed().saturating_sub(front).max(*ahead);
            *ahead
        };
        self.run_to(clock, front + ahead)
    }

    /// Runs the server's clock on by `duration`, settling at each tick; real time: sleeps.
    pub fn advance_by(&self, duration: Duration) -> Result<()> {
        match &self.kind {
            Kind::Real { .. } => {
                thread::sleep(duration);
                Ok(())
            }
            Kind::Virtual(clock) => self.run_to(clock, clock.elapsed() + duration),
        }
    }

    /// Lets the server's clock run freely again, as a paused Tokio clock does (auto-advancing whenever the runtime is
    /// idle): for the server's shutdown, whose waits must end.
    pub fn release(&self) {
        if let Kind::Virtual(clock) = &self.kind {
            let release = lock(&clock.release).take();
            drop(release);
        }
    }

    fn run_to(&self, clock: &Virtual, target: Duration) -> Result<()> {
        loop {
            let now = clock.elapsed();
            if now >= target {
                return Ok(());
            }
            clock.advance((target - now).min(TICK));
            clock.quiet()?;
            self.wait_barrier()?;
            clock.quiet()?;
        }
    }

    fn wait_barrier(&self) -> Result<()> {
        match &*lock(&self.barrier) {
            Some(barrier) => barrier(),
            None => Ok(()),
        }
    }

    fn drive<F: Future>(&self, clock: &Virtual, future: F) -> F::Output {
        let _context = clock.handle.enter();
        let wake = Arc::new(ThreadWake {
            thread: thread::current(),
            woken: AtomicBool::new(true),
        });
        let waker = Waker::from(Arc::clone(&wake));
        let mut context = Context::from_waker(&waker);
        let mut future = pin!(future);
        loop {
            if wake.woken.swap(false, Ordering::SeqCst) {
                if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                    return output;
                }
                continue;
            }
            // Nothing woke the future: the server finishes what it has at this time, which may answer it.
            if self.settle().is_err() {
                thread::park_timeout(Duration::from_millis(10));
                continue;
            }
            if wake.woken.load(Ordering::SeqCst) {
                continue;
            }
            // Still waiting: the answer needs time on the server's clock.
            if self.run_to(clock, clock.elapsed() + QUANTUM).is_err() {
                thread::park_timeout(Duration::from_millis(10));
            }
        }
    }
}

impl Drop for ServerRuntime {
    fn drop(&mut self) {
        // The server the barrier holds is dropped while its runtime still runs.
        self.clear_barrier();
        if let Kind::Virtual(clock) = &self.kind {
            clock.stop();
        }
    }
}

/// The virtual clock's runtime thread and its controls.
struct Virtual {
    handle: Handle,
    parks: Arc<Parks>,
    /// Tokio's clock when the runtime started.
    origin: tokio::time::Instant,
    /// How far the server's clock is ahead of the client's ([`ServerRuntime::advance_to`]).
    ahead: Mutex<Duration>,
    /// Dropping it ends the blocking task that keeps Tokio from advancing the clock by itself.
    release: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    exit: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Virtual {
    fn start() -> Result<Self> {
        let parks = Arc::new(Parks::default());
        let parked = Arc::clone(&parks);
        let runtime = Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .on_thread_park(move || parked.parked())
            .build()?;
        let handle = runtime.handle().clone();
        let origin = {
            let _context = handle.enter();
            tokio::time::Instant::now()
        };
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (exit, exited) = tokio::sync::oneshot::channel::<()>();
        let (held, holding) = std::sync::mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("replay-server".into())
            .spawn(move || {
                runtime.block_on(async move {
                    // Tokio advances a paused clock by itself only while no blocking task runs, so while this one
                    // waits, the clock moves only when the harness advances it.
                    let hold = tokio::task::spawn_blocking(move || {
                        let _ = released.recv();
                    });
                    let _ = held.send(());
                    let _ = hold.await;
                    let _ = exited.await;
                });
                runtime.shutdown_timeout(Duration::from_secs(1));
            })?;
        holding
            .recv()
            .map_err(|_| "the replay server's runtime did not start")?;
        Ok(Self {
            handle,
            parks,
            origin,
            ahead: Mutex::new(Duration::ZERO),
            release: Mutex::new(Some(release)),
            exit: Mutex::new(Some(exit)),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn elapsed(&self) -> Duration {
        let _context = self.handle.enter();
        tokio::time::Instant::now().duration_since(self.origin)
    }

    fn advance(&self, duration: Duration) {
        self.handle.block_on(tokio::time::advance(duration));
    }

    /// Waits until the runtime has run out of work: a task spawned now has run and the runtime parked after it, in
    /// [`QUIET_ROUNDS`] rounds. Parking polls the runtime's sockets and fires its due timers, and the next round runs
    /// what that woke.
    fn quiet(&self) -> Result<()> {
        for _ in 0..QUIET_ROUNDS {
            let token = self.parks.next_token();
            let parks = Arc::clone(&self.parks);
            drop(self.handle.spawn(async move { parks.ran(token) }));
            if !self.parks.wait_after(token) {
                return Err("the replay server's runtime stopped".into());
            }
        }
        Ok(())
    }

    fn stop(&self) {
        let release = lock(&self.release).take();
        drop(release);
        if let Some(exit) = lock(&self.exit).take() {
            let _ = exit.send(());
        }
        let thread = lock(&self.thread).take();
        if let Some(thread) = thread
            && thread.join().is_err()
        {
            tracing::error!("the replay server's runtime thread failed");
        }
    }
}

/// The runtime thread's parks, and the quiet rounds' marker tasks.
#[derive(Default)]
struct Parks {
    state: Mutex<ParkState>,
    changed: Condvar,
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
        lock(&self.state)
    }

    fn parked(&self) {
        self.lock().parks += 1;
        self.changed.notify_all();
    }

    fn next_token(&self) -> u64 {
        let mut state = self.lock();
        state.tokens += 1;
        state.tokens
    }

    fn ran(&self, token: u64) {
        let mut state = self.lock();
        state.ran = Some((token, state.parks));
        self.changed.notify_all();
    }

    /// Whether the task of `token` ran and the runtime then parked, within [`IDLE_WAIT`].
    fn wait_after(&self, token: u64) -> bool {
        let state = self.lock();
        let (state, timeout) = self
            .changed
            .wait_timeout_while(
                state,
                IDLE_WAIT,
                |state| !matches!(state.ran, Some((ran, at)) if ran == token && state.parks > at),
            )
            .unwrap_or_else(PoisonError::into_inner);
        drop(state);
        !timeout.timed_out()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakes the harness thread that polls a future of [`ServerRuntime::block_on`].
struct ThreadWake {
    thread: thread::Thread,
    woken: AtomicBool,
}

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}
