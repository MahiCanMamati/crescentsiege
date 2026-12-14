//! What a viewport's load waits on (ENG-160, Q-1855), reported by the preparation and loader threads.
//!
//! Each package preparation and each subject load gets its own [`Progress`], a step behind a mutex that the thread
//! running it writes and the viewport reads on the host's frame. The viewport keeps the [`Progress`] of the
//! preparation and the load it waits for, and drops it when it replaces or cancels them: a thread that still runs
//! reports into a step nobody reads, so a step of a superseded or cancelled load never shows.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use cs_pack_core::AssetId;
use cs_render::TextureCache;

/// What a [`super::Viewport`] that is [`super::ViewportState::Loading`] waits on (ENG-160, Q-1855), for a host to show
/// ("waiting on ...") or to decide to cancel ([`super::Viewport::cancel_load`]). Read with
/// [`super::Viewport::waiting_on`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadStep {
    /// The package is being prepared on the viewport's preparation thread: read again from its folder on a reload,
    /// its zones table read, its asset caches built.
    Preparing,
    /// The package's runtime profile is being loaded (a package the host gave without one, or a reloaded folder).
    Profile,
    /// The scene renderer and the final pass are being made (the first preparation that gets this far).
    Renderer,
    /// The subject is loading this asset: a model's asset, a look's character and then each part it wears, an
    /// effect's asset, the window registry and then each layout file a layout subject reads, or the zone asset the
    /// zones table names for a zone subject.
    Subject { asset: AssetId },
    /// The subject's textures are loading: `pending` is the texture work not done yet, load jobs on or queued for
    /// the texture workers and GPU upload jobs queued (a texture uploads in one or more jobs), falling to 0 as it
    /// finishes ([`cs_render::TextureCache::pending_count`]).
    Textures { pending: usize },
}

impl fmt::Display for LoadStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preparing => f.write_str("preparing the package"),
            Self::Profile => f.write_str("loading the runtime profile"),
            Self::Renderer => f.write_str("making the renderer"),
            Self::Subject { asset } => write!(f, "loading {asset}"),
            Self::Textures { pending } => write!(f, "loading textures ({pending} pending)"),
        }
    }
}

/// A test's probe of the steps reported: called on the reporting thread with each step, after it is stored.
#[cfg(test)]
pub(crate) type StepHook = Arc<dyn Fn(&LoadStep) + Send + Sync>;

/// The step a running preparation or load is at, shared between the thread running it and the viewport.
#[derive(Clone)]
pub(super) struct Progress {
    shared: Arc<Shared>,
}

struct Shared {
    reported: Mutex<Reported>,
    #[cfg(test)]
    hook: Option<StepHook>,
}

/// The step reported last, and the textures it waits for, if any, while the texture cache waits.
struct Reported {
    step: Option<LoadStep>,
    textures: Option<usize>,
}

impl fmt::Debug for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Progress").field(&self.step()).finish()
    }
}

impl Progress {
    /// A progress at `step`; `None` while there is nothing to name (a zone the zones table does not have).
    pub(super) fn new(step: Option<LoadStep>, #[cfg(test)] hook: Option<StepHook>) -> Self {
        Self {
            shared: Arc::new(Shared {
                reported: Mutex::new(Reported { step, textures: None }),
                #[cfg(test)]
                hook,
            }),
        }
    }

    /// The step now: the textures waited for, while they are, else the step reported last.
    pub(super) fn step(&self) -> Option<LoadStep> {
        let reported = self.lock();
        match reported.textures {
            Some(pending) => Some(LoadStep::Textures { pending }),
            None => reported.step.clone(),
        }
    }

    /// The thread moved on to `step`.
    pub(super) fn report(&self, step: LoadStep) {
        {
            let mut reported = self.lock();
            reported.step = Some(step.clone());
            reported.textures = None;
        }
        self.reported(&step);
    }

    /// `pending` textures are waited for; 0 when the wait ended.
    fn textures(&self, pending: usize) {
        self.lock().textures = (pending > 0).then_some(pending);
        if pending > 0 {
            self.reported(&LoadStep::Textures { pending });
        }
    }

    /// Reports the textures `cache` waits for while it waits, until [`Self::unobserve`].
    pub(super) fn observe(&self, cache: &mut TextureCache) {
        let progress = self.clone();
        cache.set_pending_observer(Some(Arc::new(move |pending| progress.textures(pending))));
    }

    /// Stops reporting `cache`'s textures, before the cache leaves the thread.
    pub(super) fn unobserve(cache: &mut TextureCache) {
        cache.set_pending_observer(None);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Reported> {
        // A panicking reporter fails its load; the step it left is still a step.
        self.shared
            .reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Hands `step` to a test's hook, if one is set.
    fn reported(&self, step: &LoadStep) {
        #[cfg(test)]
        if let Some(hook) = &self.shared.hook {
            hook(step);
        }
        #[cfg(not(test))]
        let _ = (self, step);
    }
}
