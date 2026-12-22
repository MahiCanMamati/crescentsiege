//! The character previews' loads on the client's worker pool (ENG-041, ENG-042, ENG-043): reading and parsing a
//! dressed model's descriptor, animation, parts and plugs runs as a task, and the frame thread only takes the result
//! when it is there, never waiting for it (ENG-070, ENG-071).

use std::sync::{Arc, mpsc};

use cs_engine::{
    assets::Result,
    tasks::{Next, Owner, Stage, Task, TaskClass, TaskId, TaskSender},
};

/// The owner of the previews' loads in the pool (ENG-043).
const OWNER: Owner = Owner("character previews");

/// One load of a preview: queued on the pool as a `high` task (ENG-067: what an open window shows; the select scene's
/// slot models are `blocking`, [`Self::start_as`]), or, for a host with no pool (captures, tools), already run in
/// place. Dropping it cancels a load not yet run (ENG-046), and the result of one running is dropped with its channel,
/// so a newer request that replaces it never sees it.
pub(crate) struct PoolLoad<T> {
    state: State<T>,
}

enum State<T> {
    Done(Option<Result<T>>),
    Queued {
        tasks: TaskSender,
        task: TaskId,
        result: mpsc::Receiver<Result<T>>,
    },
}

impl<T> std::fmt::Debug for PoolLoad<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.state {
            State::Done(result) => f.debug_tuple("Done").field(&result.is_some()).finish(),
            State::Queued { task, .. } => f.debug_tuple("Queued").field(task).finish(),
        }
    }
}

impl<T: Send + 'static> PoolLoad<T> {
    /// Queues `load` on `tasks`, or runs it on the calling thread when there is no pool. A refused submission
    /// (ENG-047) is the load's failure.
    pub(crate) fn start(
        tasks: Option<&TaskSender>,
        log: &LoadLog,
        description: impl Into<Arc<str>>,
        load: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Self {
        Self::start_as(TaskClass::High, tasks, log, description, load)
    }

    /// [`Self::start`] in the priority class `class` (ENG-044): the select scene's slot models are `blocking` in the
    /// character-select context (ENG-067, Q-2154).
    pub(crate) fn start_as(
        class: TaskClass,
        tasks: Option<&TaskSender>,
        log: &LoadLog,
        description: impl Into<Arc<str>>,
        load: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Self {
        let load = log.wrap(class, load);
        let Some(tasks) = tasks else {
            return Self {
                state: State::Done(Some(load())),
            };
        };
        let (send, result) = mpsc::sync_channel(1);
        let stage = Stage::new(move || {
            let _ = send.send(load());
            Next::done(())
        });
        let task = Task::new(OWNER, class, description, stage).detached();
        let state = match tasks.submit(task) {
            Ok(task) => State::Queued {
                tasks: tasks.clone(),
                task,
                result,
            },
            Err(error) => State::Done(Some(Err(error.to_string().into()))),
        };
        Self { state }
    }
}

impl<T> PoolLoad<T> {
    /// The load's result once it has finished, taken once; `None` while it is queued or running. Never waits.
    pub(crate) fn poll(&mut self) -> Option<Result<T>> {
        let state = std::mem::replace(&mut self.state, State::Done(None));
        let (result, state) = match state {
            State::Done(result) => (result, State::Done(None)),
            State::Queued { tasks, task, result } => match result.try_recv() {
                Ok(value) => (Some(value), State::Done(None)),
                // A load that panicked (ENG-049) or was dropped at quit closed its channel.
                Err(mpsc::TryRecvError::Disconnected) => {
                    (Some(Err("the preview load stopped".into())), State::Done(None))
                }
                Err(mpsc::TryRecvError::Empty) => (None, State::Queued { tasks, task, result }),
            },
        };
        self.state = state;
        result
    }
}

impl<T> Drop for PoolLoad<T> {
    fn drop(&mut self) {
        if let State::Queued { tasks, task, .. } = &self.state {
            tasks.cancel(*task);
        }
    }
}

/// The threads the previews' loads ran on, for the tests of ENG-041 (the frame thread reads nothing); nothing outside
/// tests.
#[derive(Debug, Default, Clone)]
pub(crate) struct LoadLog {
    #[cfg(test)]
    ran_on: Arc<std::sync::Mutex<Vec<(String, TaskClass)>>>,
}

impl LoadLog {
    #[cfg(not(test))]
    fn wrap<T>(
        &self,
        _class: TaskClass,
        load: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> impl FnOnce() -> Result<T> + Send + 'static {
        load
    }

    #[cfg(test)]
    fn wrap<T>(
        &self,
        class: TaskClass,
        load: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> impl FnOnce() -> Result<T> + Send + 'static {
        let ran_on = Arc::clone(&self.ran_on);
        move || {
            let thread = std::thread::current();
            ran_on
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((thread.name().unwrap_or_default().to_owned(), class));
            load()
        }
    }

    /// The name of the thread each load ran on, in the order they ran.
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    pub(crate) fn threads(&self) -> Vec<String> {
        self.ran().into_iter().map(|(thread, _)| thread).collect()
    }

    /// The priority class each load ran in, in the order they ran (ENG-044).
    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    pub(crate) fn classes(&self) -> Vec<TaskClass> {
        self.ran().into_iter().map(|(_, class)| class).collect()
    }

    #[cfg(all(test, feature = "gpu", feature = "dev"))]
    fn ran(&self) -> Vec<(String, TaskClass)> {
        self.ran_on
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
