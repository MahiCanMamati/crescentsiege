//! A viewport's package, prepared off the host's thread (ENG-160, Q-1831).
//!
//! Creating a viewport (`Viewport::new`), replacing its package (`Viewport::replace_package`) and reloading a
//! folder package (`Viewport::reload`) do no file I/O or table parsing on the caller's thread. Each starts a
//! [`Preparation`] on a thread of its own, which reads the folder package again when reloading, loads the runtime
//! profile when the host gave none, reads and parses the zones table unless the host passed one in, builds the asset
//! caches and, the first time, the scene renderer and the final pass; on a package change with a subject set it also
//! loads that subject again into the new caches. A later `Viewport::update` (or `Viewport::wait_prepared`) applies
//! the result. A newer preparation replaces a running one, whose result is then dropped on its thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use cs_engine::assets::{Assets, RuntimeProfile};
use cs_engine::scene::camera::Camera;
use cs_engine::scene::{SceneRenderer, zones_for_release};
use cs_pack_core::{AssetId, Limits, Resolver};
use cs_platform::window::PixelSize;
use cs_render::{GpuDevice, RenderOptions, RenderSettings};
use cs_world::zone::Zones;

use super::progress::{LoadStep, Progress};
use super::{
    Carried, LoadedScene, Loader, Pending, Scene, Tables, ViewportError, compose, load_error, panic_message,
    render_error,
};
use crate::dressing::DressingTables;
use crate::package::ProgressSink;

/// The name of the thread a viewport's package is prepared on.
pub(super) const PREPARE_THREAD: &str = "cs-viewport-prepare";

/// A test's stand-in for a slow package: called on the preparation thread before it reads anything.
#[cfg(test)]
pub(crate) type PrepareHook = Arc<dyn Fn() + Send + Sync>;

/// Where a preparation reads its package from.
pub(super) enum Source {
    /// A package the host opened (creation, `Viewport::replace_package`); its runtime profile is loaded here
    /// when the host gave none.
    Opened {
        resolver: Arc<Resolver>,
        profile: Option<Box<RuntimeProfile>>,
    },
    /// A folder package read again (`Viewport::reload`), kept only when one of `changed` differs from
    /// `current`.
    Folder {
        folder: PathBuf,
        limits: Limits,
        changed: Vec<AssetId>,
        current: Arc<Resolver>,
    },
}

/// The scene renderer and final pass a viewport draws with, made for the package profile's render options.
pub(super) struct Drawing {
    pub options: RenderOptions,
    pub renderer: SceneRenderer,
    pub compose: compose::Compose,
}

/// A subject loaded again into the new package's caches: a package change with a subject set and none waiting.
pub(super) struct Again {
    pub pending: Pending,
    pub camera: Camera,
    pub resolution: PixelSize,
}

/// One package preparation, with everything it needs, owned.
pub(super) struct Preparation {
    pub source: Source,
    /// Profile overrides applied when the profile is loaded here.
    pub overrides: Vec<String>,
    /// Where the profile loaded here and a folder read again report their warnings; `None` prints them.
    pub sink: Option<Arc<dyn ProgressSink>>,
    /// The zones table the host already read; `None` reads it from the package.
    pub zones: Option<Arc<Zones>>,
    pub gpu: GpuDevice,
    pub settings: RenderSettings,
    pub target_format: wgpu::TextureFormat,
    /// The render options the viewport draws with; `None` makes the renderer and the final pass from the package
    /// profile (the first preparation that succeeds).
    pub options: Option<RenderOptions>,
    /// What the host set on the caches the new ones replace.
    pub carried: Option<Carried>,
    pub again: Option<Again>,
    /// A change of a package the viewport holds: a failure is [`ViewportError::Reload`] and a zones table that does
    /// not open fails it, as a reload always did. On creation the zones table's failure is only noted.
    pub change: bool,
    /// Where the preparation reports its steps (Q-1855).
    pub progress: Progress,
    #[cfg(test)]
    pub hook: Option<PrepareHook>,
}

/// A prepared package.
pub(super) struct Prepared {
    pub resolver: Arc<Resolver>,
    /// The new caches, with the subject loaded again into them when [`Self::subject`] is `Some(Ok)`.
    pub loaded: LoadedScene,
    /// How loading the subject again went, if it was.
    pub subject: Option<Result<(), ViewportError>>,
    pub zones: Option<Arc<Zones>>,
    pub zones_error: Option<String>,
    /// The looks and item tables for dressed subjects (ENG-165), or why they did not open.
    pub dressing: Tables,
    /// The renderer and final pass, when this preparation made them.
    pub drawing: Option<Drawing>,
}

/// What a preparation sends back.
pub(super) enum Outcome {
    Prepared(Box<Prepared>),
    /// A reload whose named assets did not change: the viewport keeps its package.
    Unchanged,
    Failed(ViewportError),
}

impl Preparation {
    /// Starts the preparation on a thread of its own; its outcome arrives on the returned channel. A panic in it
    /// fails the preparation.
    pub(super) fn spawn(self) -> std::io::Result<mpsc::Receiver<Outcome>> {
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new()
            .name(PREPARE_THREAD.to_owned())
            .spawn(move || {
                let change = self.change;
                let outcome = catch_unwind(AssertUnwindSafe(|| self.run())).unwrap_or_else(|panic| {
                    let reason = format!(
                        "the package's preparation stopped: {}",
                        panic_message(panic.as_ref())
                    );
                    Outcome::Failed(if change {
                        ViewportError::Reload(reason)
                    } else {
                        ViewportError::Load(reason)
                    })
                });
                // A viewport that dropped or replaced this preparation no longer listens.
                let _ = send.send(outcome);
            })?;
        Ok(receive)
    }

    fn run(self) -> Outcome {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook();
        }
        let change = self.change;
        match self.prepare() {
            Ok(Some(prepared)) => Outcome::Prepared(Box::new(prepared)),
            Ok(None) => Outcome::Unchanged,
            Err(error) if change => Outcome::Failed(match error {
                ViewportError::Reload(_) => error,
                other => ViewportError::Reload(other.to_string()),
            }),
            Err(error) => Outcome::Failed(error),
        }
    }

    /// Reads, parses and builds the package; `None` for a reload of unchanged assets.
    fn prepare(self) -> Result<Option<Prepared>, ViewportError> {
        let Self {
            source,
            overrides,
            sink,
            zones,
            gpu,
            settings,
            target_format,
            options,
            carried,
            again,
            change,
            progress,
            ..
        } = self;
        let load_profile = |resolver: &Resolver| {
            progress.report(LoadStep::Profile);
            let profile = load_runtime_profile(resolver, &overrides, sink.as_deref()).map_err(load_error);
            progress.report(LoadStep::Preparing);
            profile
        };
        let (resolver, profile) = match source {
            Source::Opened { resolver, profile } => {
                let profile = match profile {
                    Some(profile) => *profile,
                    None => load_profile(&resolver)?,
                };
                (resolver, profile)
            }
            Source::Folder {
                folder,
                limits,
                changed,
                current,
            } => {
                let resolver = cs_pack::load_folder_with(
                    &folder,
                    None,
                    &limits,
                    &crate::package::supported_formats(),
                    sink.clone(),
                )
                .map_err(|error| ViewportError::Reload(error.to_string()))?;
                let differs = changed.iter().any(|id| {
                    let before = current.get(id).map(|asset| asset.entry());
                    let after = resolver.get(id).map(|asset| asset.entry());
                    before != after
                });
                if !differs {
                    return Ok(None);
                }
                let profile = load_profile(&resolver)?;
                (Arc::new(resolver), profile)
            }
        };
        let (zones, zones_error) = match zones {
            Some(zones) => (Some(zones), None),
            None => match zones_for_release(&resolver, &profile) {
                Ok(zones) => (zones.map(Arc::new), None),
                Err(error) if change => return Err(ViewportError::Reload(error.to_string())),
                Err(error) => (None, Some(error.to_string())),
            },
        };
        let dressing = dressing_tables(&resolver, &profile);
        let drawing = match options {
            Some(_) => None,
            None => {
                progress.report(LoadStep::Renderer);
                let options = settings.render_options(profile.render);
                let drawing = Drawing {
                    options,
                    renderer: SceneRenderer::new(&gpu, options).map_err(render_error)?,
                    compose: compose::Compose::new(&gpu, options, target_format),
                };
                progress.report(LoadStep::Preparing);
                Some(drawing)
            }
        };
        let options = drawing
            .as_ref()
            .map_or(options.unwrap_or_default(), |drawing| drawing.options);
        let mut assets =
            Assets::new(gpu.clone(), Arc::clone(&resolver), profile, &settings).map_err(load_error)?;
        if let Some(carried) = carried {
            carried.apply(&mut assets);
        }
        progress.observe(&mut assets.textures);
        let (scene, camera, subject) = match again {
            None => (Scene::None, None, None),
            Some(again) => {
                let mut camera = again.camera.clone();
                let loaded = Loader {
                    gpu: &gpu,
                    options,
                    settings: &settings,
                    resolution: again.resolution,
                    zones: zones.as_deref(),
                    zones_error: zones_error.as_deref(),
                    dressing: dressing.as_deref().map_err(String::as_str),
                    assets: &mut assets,
                    camera: &mut camera,
                    progress: Some(&progress),
                }
                .load(&again.pending, Scene::None);
                match loaded {
                    Ok(scene) => (scene, (camera != again.camera).then_some(camera), Some(Ok(()))),
                    Err((error, _)) => (Scene::None, None, Some(Err(error))),
                }
            }
        };
        // The caches go to the host's thread, where nothing reads this preparation's step.
        Progress::unobserve(&mut assets.textures);
        Ok(Some(Prepared {
            resolver,
            loaded: LoadedScene {
                scene,
                assets,
                camera,
            },
            subject,
            zones,
            zones_error,
            dressing,
            drawing,
        }))
    }
}

/// Loads the package's runtime profile. With a `sink`, the profile's load warnings go to it as `warning: <message>`
/// and none to standard error (ENG-164); without one, the load prints them, as a runtime profile load does.
fn load_runtime_profile(
    resolver: &Resolver,
    overrides: &[String],
    sink: Option<&dyn ProgressSink>,
) -> cs_engine::assets::Result<RuntimeProfile> {
    let load = || RuntimeProfile::load(resolver, overrides);
    let Some(sink) = sink else {
        return load();
    };
    let (profile, warnings) = cs_profile::collect_warnings(load);
    for warning in warnings {
        sink.diagnostic(&format!("warning: {warning}"));
    }
    profile
}

/// The package's looks and item tables for dressed subjects (ENG-165): opened here, once per package, so that a
/// dressed subject's load and its first step ([`super::Viewport::waiting_on`]) need no table read on the host's
/// thread. A package without a looks table, or whose tables do not open, keeps the reason; only a dressed subject
/// fails with it.
fn dressing_tables(resolver: &Resolver, profile: &RuntimeProfile) -> Tables {
    let looks = crate::dressing::LOOKS_TABLE;
    let present = looks
        .parse::<AssetId>()
        .is_ok_and(|id| resolver.get(&id).is_some());
    if !present {
        return Err(format!("the package has no looks table ({looks})"));
    }
    DressingTables::open(resolver, profile)
        .map(Arc::new)
        .map_err(|error| error.to_string())
}
