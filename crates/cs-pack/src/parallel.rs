//! Ordered parallel work for `cs-pack build`: outputs compile on several threads and are taken back in input order,
//! so the blobs, the manifest, the diagnostics and the first error do not depend on the thread count (ARCH-031).

use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    sync::{Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
};

use crate::files::Result;

/// Results computed ahead of the oldest one not yet taken back, per worker thread.
const AHEAD_PER_JOB: usize = 2;

/// The default thread count of `cs-pack build --jobs`: the available parallelism, or 1 if unknown.
pub(crate) fn default_jobs() -> NonZeroUsize {
    thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}

struct Queue {
    /// The next index to compute.
    next: usize,
    /// How many results `commit` has taken back.
    committed: usize,
    stop: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.changed.notify_all();
    }
}

/// Stops the workers if a worker or the committing thread unwinds, so the scope can end and re-raise the panic.
struct StopOnPanic<'a>(&'a Shared);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.stop();
        }
    }
}

/// Compute `compute(item)` for every item on up to `jobs` threads and pass each result to `commit` on the calling
/// thread, in item order. With one job, each result is committed before the next is computed, as a
/// plain loop would. Otherwise at most `jobs * AHEAD_PER_JOB` results wait to be committed at a time, which bounds
/// the memory held. The first `commit` error stops the work and is returned; later results are dropped.
pub(crate) fn ordered<T: Sync, R: Send>(
    items: &[T],
    jobs: NonZeroUsize,
    compute: impl Fn(&T) -> R + Sync,
    mut commit: impl FnMut(&T, R) -> Result<()>,
) -> Result<()> {
    let count = items.len();
    let jobs = jobs.get().min(count);
    if jobs <= 1 {
        for item in items {
            commit(item, compute(item))?;
        }
        return Ok(());
    }
    let window = jobs.saturating_mul(AHEAD_PER_JOB);
    let shared = Shared {
        queue: Mutex::new(Queue {
            next: 0,
            committed: 0,
            stop: false,
        }),
        changed: Condvar::new(),
    };
    thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for _ in 0..jobs {
            let (send, shared, compute) = (send.clone(), &shared, &compute);
            scope.spawn(move || {
                let _stop = StopOnPanic(shared);
                loop {
                    let (index, item) = {
                        let mut queue = shared.lock();
                        while !queue.stop && queue.next < count && queue.next >= queue.committed + window {
                            queue = shared.changed.wait(queue).unwrap_or_else(PoisonError::into_inner);
                        }
                        let index = queue.next;
                        match items.get(index) {
                            Some(item) if !queue.stop => {
                                queue.next += 1;
                                (index, item)
                            }
                            _ => return,
                        }
                    };
                    if send.send((index, compute(item))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(send);
        // Should `commit` panic, the workers stop too, so the scope can end.
        let _stop = StopOnPanic(&shared);
        let mut pending = BTreeMap::new();
        let mut committed = 0;
        let mut result = Ok(());
        // A worker that panics stops the others; the closed channel ends this loop and the scope re-raises the panic.
        'receive: while committed < count {
            let Ok((index, value)) = receive.recv() else {
                break;
            };
            pending.insert(index, value);
            while let Some((item, value)) = pending
                .remove(&committed)
                .and_then(|value| Some((items.get(committed)?, value)))
            {
                result = commit(item, value);
                committed += 1;
                if result.is_err() {
                    break 'receive;
                }
                shared.lock().committed = committed;
                shared.changed.notify_all();
            }
        }
        shared.stop();
        result
    })
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use super::*;

    fn indices(count: usize) -> Vec<usize> {
        (0..count).collect()
    }

    fn jobs(count: usize) -> NonZeroUsize {
        NonZeroUsize::new(count).unwrap_or(NonZeroUsize::MIN)
    }

    // ARCH-031: results come back in index order whatever order the threads finish in.
    #[test]
    fn arch_031_ordered_commits_in_index_order() {
        for threads in [1, 2, 4, 9] {
            let mut seen = Vec::new();
            ordered(
                &indices(40),
                jobs(threads),
                |&index| {
                    // Earlier indices finish last.
                    thread::sleep(Duration::from_micros(((40 - index) * 50) as u64));
                    index * 3
                },
                |&index, value| {
                    assert_eq!(value, index * 3);
                    seen.push(index);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(seen, (0..40).collect::<Vec<_>>(), "{threads} jobs");
        }
    }

    // ARCH-031: the first error in index order is returned, and nothing after it is committed.
    #[test]
    fn arch_031_ordered_stops_at_the_first_error_in_index_order() {
        for threads in [1, 4] {
            let mut seen = Vec::new();
            let error = ordered(
                &indices(30),
                jobs(threads),
                |&index| {
                    thread::sleep(Duration::from_micros(((30 - index) * 50) as u64));
                    if index == 7 || index == 20 {
                        Err(format!("failed at {index}"))
                    } else {
                        Ok(index)
                    }
                },
                |&index, value| {
                    seen.push(index);
                    Ok(value.map(drop)?)
                },
            )
            .unwrap_err();
            assert_eq!(error.to_string(), "failed at 7");
            assert_eq!(seen, (0..=7).collect::<Vec<_>>(), "{threads} jobs");
        }
    }

    // At most `jobs * AHEAD_PER_JOB` results are computed ahead of the oldest uncommitted one.
    #[test]
    fn ordered_bounds_the_results_in_flight() {
        let started = AtomicUsize::new(0);
        let mut most_ahead = 0;
        ordered(
            &indices(100),
            jobs(4),
            |&index| {
                started.fetch_add(1, Ordering::SeqCst);
                if index == 0 {
                    thread::sleep(Duration::from_millis(50));
                }
            },
            |&index, ()| {
                most_ahead = most_ahead.max(started.load(Ordering::SeqCst) - index);
                Ok(())
            },
        )
        .unwrap();
        assert!(most_ahead <= 4 * AHEAD_PER_JOB, "{most_ahead}");
    }
}
