//! A capture replay's loads on its virtual clock (Q-2023, REF-030): what the replay draws depends on its steps and
//! the server's traffic only, not on how long the client's asynchronous loads take in real time.
//!
//! The world loads entities' outfits on worker threads, and decodes textures and meshes on the caches' own threads.
//! In play each is used from the first frame after it finishes, so an outfit that finishes a few frames later starts
//! its idle, its load fade and its attached effects a few frames later, and a texture that arrives later draws its
//! placeholder for longer. A replay on its virtual clock instead runs the entities' outfit loads on a pool of its own
//! ([`LoadSettle`]) and, at each step boundary, waits until that pool has run every load queued on it; and every
//! texture and mesh the world asked for is resident (or failed) before the step's world update looks at it again and
//! before the frame is drawn ([`finish_loads`]). A load asked for in one step is therefore always ready at the next.

use std::time::{Duration, Instant};

use cs_engine::{
    assets::{Assets, LOAD_TIMEOUT, Result},
    tasks::{CompletionSource, PoolConfig, TaskPool, TaskSender},
};

/// The replay pool's workers: as many as an entity scene's own pool starts.
const WORKERS: u8 = 2;
/// How long one wait for the pool's next completion lasts before the pool's figures are read again: a cancelled
/// task delivers none.
const POLL: Duration = Duration::from_millis(5);

/// The worker pool a replay on its virtual clock runs its world's entity outfit loads on, which it waits for at each
/// step boundary (Q-2023).
#[derive(Debug)]
pub(crate) struct LoadSettle {
    pool: TaskPool,
    hold: hold::Hold,
}

impl LoadSettle {
    /// Starts the pool, with the developer build's test hold if `CS_LOAD_TEST_HOLD_MS` asks for one.
    pub(crate) fn start() -> Result<Self> {
        let hold = hold::Hold::from_env();
        Self::with_hold(hold.hold)
    }

    /// [`Self::start`] with the test hold `hold`, whatever `CS_LOAD_TEST_HOLD_MS` says.
    pub(super) fn with_hold(hold: Option<Duration>) -> Result<Self> {
        let hold = hold::Hold::new(hold);
        let config = PoolConfig::new(
            WORKERS,
            PoolConfig::default().task_queue_max(),
            PoolConfig::default().inflight_mib(),
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            pool: TaskPool::start(&config)?,
            hold,
        })
    }

    /// What the world's entity scene submits its outfit loads with.
    pub(crate) fn sender(&self) -> TaskSender {
        self.pool.sender()
    }

    /// The step boundary: waits until the pool has run every load queued on it, its result in the load's channel,
    /// and takes the pool's completions, which carry nothing more (a failed load reports through its channel). Fails
    /// after [`LOAD_TIMEOUT`] with a load still pending. The test hold's tasks are not loads: with nothing queued
    /// behind them it does not wait for them.
    pub(crate) fn settle(&self) -> Result<()> {
        let deadline = Instant::now() + LOAD_TIMEOUT;
        loop {
            while self.pool.try_next().is_some() {}
            let stats = self.pool.stats();
            let pending = stats.queued.iter().sum::<usize>() + stats.busy;
            if pending <= self.hold.outstanding() {
                while self.pool.try_next().is_some() {}
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "the replay's entity loads did not finish within {LOAD_TIMEOUT:?} ({} queued, {} running)",
                    stats.queued.iter().sum::<usize>(),
                    stats.busy
                )
                .into());
            }
            let _ = self.pool.next_timeout(remaining.min(POLL));
        }
    }

    /// The developer build's test hold (`CS_LOAD_TEST_HOLD_MS`), after the step boundary: each worker stops for the
    /// hold before the loads the step queues.
    pub(crate) fn hold(&self) {
        self.hold.submit(&self.pool.sender(), usize::from(WORKERS));
    }
}

/// Makes every texture and mesh `assets` has asked for resident, or failed, uploading it whole: the meshes first, then
/// the textures (Q-2023). Fails after [`LOAD_TIMEOUT`] with a load still pending.
pub(crate) fn finish_loads(assets: &mut Assets) -> Result<()> {
    let deadline = Instant::now() + LOAD_TIMEOUT;
    loop {
        assets.meshes.upload_frame()?;
        if !assets.meshes.has_pending_work() {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("the replay's meshes did not finish loading within {LOAD_TIMEOUT:?}").into());
        }
        assets.meshes.wait_for_worker(remaining)?;
    }
    assets.textures.finish_pending(LOAD_TIMEOUT)?;
    Ok(())
}

mod hold {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use cs_engine::tasks::{Next, Owner, Stage, Task, TaskClass, TaskSender};

    const OWNER: Owner = Owner("replay-load-hold");

    /// A test hook of the developer build (Q-2023, REF-030): with `CS_LOAD_TEST_HOLD_MS=<n>` every worker of the
    /// replay's load pool stops for n ms at each step boundary before it runs the loads the step queues, as a busy
    /// machine's slow disk or scheduler holds them, so a test can show that what a replay draws does not depend on how
    /// long its loads take.
    #[derive(Debug, Default)]
    pub(super) struct Hold {
        pub(super) hold: Option<Duration>,
        /// The holds submitted and not over yet.
        running: Arc<AtomicUsize>,
    }

    impl Hold {
        pub(super) fn from_env() -> Self {
            Self::new(
                std::env::var("CS_LOAD_TEST_HOLD_MS")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .filter(|hold| *hold > 0)
                    .map(Duration::from_millis),
            )
        }

        pub(super) fn new(hold: Option<Duration>) -> Self {
            Self {
                hold,
                ..Self::default()
            }
        }

        /// The holds submitted and not over yet, queued or running.
        pub(super) fn outstanding(&self) -> usize {
            self.running.load(Ordering::Acquire)
        }

        /// Occupies each of the pool's `workers` for the hold, ahead of the loads queued after it, unless the last
        /// holds are still running.
        pub(super) fn submit(&self, tasks: &TaskSender, workers: usize) {
            let Some(hold) = self.hold else { return };
            if self.running.load(Ordering::Acquire) > 0 {
                return;
            }
            for _ in 0..workers {
                let running = Arc::clone(&self.running);
                running.fetch_add(1, Ordering::AcqRel);
                let stage = Stage::new(move || {
                    std::thread::sleep(hold);
                    running.fetch_sub(1, Ordering::AcqRel);
                    Next::done(())
                });
                if tasks
                    .submit(Task::new(OWNER, TaskClass::Blocking, "load hold", stage))
                    .is_err()
                {
                    self.running.fetch_sub(1, Ordering::AcqRel);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use cs_engine::tasks::{Next, Owner, Stage, Task, TaskClass};

    use super::*;

    const OWNER: Owner = Owner("settle-test");

    /// A load on the replay's pool that takes `took` and then reports.
    fn load(settle: &LoadSettle, took: Duration) -> mpsc::Receiver<()> {
        let (done, finished) = mpsc::channel();
        let stage = Stage::new(move || {
            std::thread::sleep(took);
            let _ = done.send(());
            Next::done(())
        });
        settle
            .sender()
            .submit(Task::new(OWNER, TaskClass::Normal, "load", stage))
            .unwrap();
        finished
    }

    /// Q-2023 (REF-030): the replay's step boundary waits until every load queued on its pool has run, more than the
    /// pool has workers among them, however long they take; an idle pool holds it up no further.
    #[test]
    fn ref_q2023_the_step_boundary_waits_for_every_load_on_the_replay_pool() {
        let settle = LoadSettle::with_hold(None).unwrap();
        let loads: Vec<_> = (0..5).map(|_| load(&settle, Duration::from_millis(40))).collect();
        settle.settle().unwrap();
        for (index, load) in loads.iter().enumerate() {
            assert!(
                load.try_recv().is_ok(),
                "load {index} had not run by the step boundary"
            );
        }
        let started = Instant::now();
        settle.settle().unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    /// Q-2023 (REF-030): the test hold (`CS_LOAD_TEST_HOLD_MS`) keeps the replay pool's workers from the loads queued
    /// after it, and the step boundary waits for those loads, so for the hold too; with no load behind it, the
    /// boundary does not wait for the hold.
    #[test]
    fn ref_q2023_the_step_boundary_waits_for_loads_behind_the_test_hold_but_not_for_the_hold_alone() {
        const HOLD: Duration = Duration::from_millis(600);
        let settle = LoadSettle::with_hold(Some(HOLD)).unwrap();
        let started = Instant::now();
        settle.hold();
        settle.settle().unwrap();
        assert!(
            started.elapsed() < HOLD / 2,
            "waited {:?} for the hold alone",
            started.elapsed()
        );
        let held = load(&settle, Duration::ZERO);
        settle.settle().unwrap();
        assert!(
            held.try_recv().is_ok(),
            "the held load had not run by the step boundary"
        );
        assert!(
            started.elapsed() >= HOLD,
            "the load ran {:?} after the hold began",
            started.elapsed()
        );
    }
}
