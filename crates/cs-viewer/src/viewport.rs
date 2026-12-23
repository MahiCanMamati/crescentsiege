//! The embeddable viewport (ENG-160, ENG-161): one subject of an opened package, drawn with the engine's own
//! renderer, UI system, animation and effects code into a rectangle of a host's target.
//!
//! The host owns the window, the GPU device and its queue. It creates a [`Viewport`] on its [`GpuDevice`] (whose
//! [`GpuDevice::device`] and [`GpuDevice::queue`] are the device and queue the viewport uses) for one target format,
//! and each frame calls [`Viewport::update`] and then [`Viewport::render`] with its target view and a rectangle. It
//! changes the subject ([`Viewport::set_subject`]), the camera ([`Viewport::orbit`], [`Viewport::pan`],
//! [`Viewport::zoom`], [`Viewport::set_camera`]) and the resolution ([`Viewport::set_resolution`]) at any frame
//! through plain methods; the viewport reads no window events.
//!
//! A new subject is not loaded inside [`Viewport::set_subject`]: the viewport is [`ViewportState::Loading`] from then
//! until the subject is ready, and the subject shown before stays drawn. The host's next [`Viewport::update`] starts
//! the load: it hands the subject to the viewport's loader thread, which builds fresh asset caches for the package
//! and runs the engine's loaders there (they read, decompress and decode on the caches' worker threads, write to the
//! GPU through the device's queue, and the loader thread waits for them, never the host's frame). Each later update
//! returns at once while it runs and keeps ticking the subject shown before; the update that finds it finished swaps
//! the new scene and its caches in (dropping the old ones) and makes the viewport [`ViewportState::Ready`]. Every
//! kind of subject loads this way. A subject set again replaces the one waiting or
//! loading: a waiting one is never loaded, and a running load's result is discarded at its next step, so the newest
//! subject always wins. A load that fails (or panics on the loader thread) leaves the viewport
//! [`ViewportState::Failed`] with the reason as a [`ViewportError`] value and draws nothing of it. A host without a
//! frame loop (a test, a headless tool) waits with [`Viewport::wait_ready`], or loads on its own thread with
//! [`Viewport::load_pending`].
//!
//! Neither creating a viewport nor changing its package reads a file or parses a table on the host's thread (Q-1831).
//! [`Viewport::new`], [`Viewport::replace_package`] and [`Viewport::reload`] return at once and prepare the package
//! on a thread of the viewport's own: the runtime profile (unless the host gave one), the zones table (unless the
//! host passed in one it read, [`ViewportConfig::zones`]), the asset caches and, the first time, the renderer. Until
//! an update finds the preparation finished the viewport is [`ViewportState::Loading`]: a new viewport draws an
//! empty placeholder picture, and on a package change the subject shown before stays drawn. A subject set meanwhile
//! waits for the package. A preparation that fails (or panics) is a [`ViewportError`] value: a new viewport is
//! [`ViewportState::Failed`]; a changed package that does not prepare keeps the package and subject shown before and
//! the update that finds it returns the error. [`Viewport::wait_prepared`] waits for a preparation.
//!
//! While it loads, the viewport says what it waits on (ENG-160, Q-1855): [`Viewport::waiting_on`] is the
//! [`LoadStep`] the preparation or the subject's load is at (preparing the package, the runtime profile, the
//! renderer, a subject asset by its ID, or the textures with the count still pending), which the preparation and
//! loader threads report as they go, so a host can show it (CONV-056). The host can cancel a running load with
//! [`Viewport::cancel_load`]: the viewport drops it and returns to the last subject it had ready, or to empty,
//! without waiting for its threads.
//!
//! An effect subject is framed by what it draws (ENG-160): its load samples one loop of the effect on the loader
//! thread and keeps the world box around everything the loop draws, grown by a 10 % margin, which
//! [`Viewport::bounds`] returns and the camera frames. One that draws nothing in its loop frames a default 2 m box at
//! the origin and says why ([`Viewport::effect_visibility`], [`EffectVisibility::NothingDrawn`]), for the host to
//! show.

mod character;
mod compose;
mod effect;
mod layout;
mod prepare;
mod progress;
#[cfg(test)]
#[cfg(feature = "gpu")]
mod tests;

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use cs_engine::assets::{
    Assets, LOAD_TIMEOUT, PrerequisiteMissing, RuntimeProfile, TextureGroup, TextureGroups,
};
use cs_engine::capture::model::Capture;
use cs_engine::scene::camera::{Aabb, Camera};
use cs_engine::scene::character::CharacterAction;
use cs_engine::scene::{
    DebugViews, Object, Preview, SceneRenderer, View, WorldEntry, WorldFrame, WorldScene,
};
use cs_pack_core::{AssetId, AssetKind, Limits, Resolver};
use cs_platform::window::PixelSize;
use cs_render::passes::{FrameStats, PreparedScene};
use cs_render::settings::Quality;
use cs_render::ui::PreparedUi;
use cs_render::{GpuDevice, ProfileSettings, RenderOptions, RenderSettings};
use cs_world::effects::instance::EffectSerials;
/// The zones table a host may pass in through [`ViewportConfig::zones`].
pub use cs_world::zone::Zones;
use glam::Vec3;

use prepare::{Outcome, Preparation, Prepared, Source};
pub use progress::LoadStep;
use progress::Progress;
#[cfg(test)]
pub(crate) use progress::StepHook;

use crate::capture::effects::EffectScene;
use crate::dressing::DressingTables;
pub use crate::dressing::{ClipSlot, Dressing, DressingResult};
use crate::package::{OpenedPackage, PackageOrigin, ProgressSink};
pub use character::ClipStatus;
use character::ObjectScene;
use effect::EffectSubject;
pub use effect::{EffectVisibility, NothingDrawn};

/// One thing a viewport shows (ENG-160).
#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    /// A window of the package's window registry, by its registry name, laid out at the viewport's resolution as the
    /// game lays it out, with its textures and fonts. There is no game state: controls show their layout defaults.
    LayoutWindow {
        window: String,
        /// The layout set: the key of a registry window's per-set layouts. `None` is the profile's default set.
        set: Option<u32>,
        /// The UI scale; `None` is the profile's `ui.scale` default.
        ui_scale: Option<f64>,
    },
    /// The HUD (HUD-001), drawn together as [`Subject::LayoutWindow`] draws one window. By default only the windows
    /// `cs-client` shows on entering the world with no input ([`cs_profile::engine::hud::WindowRole::entry_set`]:
    /// the bars, task bar, hot keys, chat and info box, and the minimap under HUD-150's rule, as on entry into a zone
    /// with a map); `all_windows` draws every HUD window the registry names instead, for layout work (ENG-160, Q-2220),
    /// with the windows of the `hides_others` style (the world map, help; the registry entry's styles and the layout
    /// file's own, as `cs-client` reads them, Q-2227) drawn first, behind the rest. Each window shows its world-entry
    /// state that needs no game data: the hot-key bar only the group of `hotkeys.window.start_layout` (SKC-036,
    /// Q-2226), and an anchored bar on that group's rectangle, as world entry places it (Q-2227).
    HudSet {
        set: Option<u32>,
        ui_scale: Option<f64>,
        all_windows: bool,
    },
    /// A mesh, shape or character asset as authored.
    Model(AssetId),
    /// A character assembled from a look, posed by a clip; [`Viewport::set_heading`] turns it.
    Character(Look),
    /// A character dressed from a looks row, an appearance and an equipment list as `cs-client` dresses a player
    /// (ENG-165, [`crate::dressing::dress`]), showing the dressing's clip slot or its rest pose.
    /// [`Viewport::set_heading`] turns it, the clip controls ([`Viewport::select_clip`], [`Viewport::clip_status`])
    /// play it, and [`Viewport::dressing`] says what it wears and why.
    Dressed(Dressing),
    /// A zone of the package's zones table, by its row ID.
    Zone { id: u32, view: ZoneView },
    /// An effect asset, started again each time it ends, framed by what one loop of it draws
    /// ([`Viewport::bounds`], [`Viewport::effect_visibility`]).
    Effect(AssetId),
    /// A front-end screen (GST-001) by its screen ID, without a server: the windows of the front-end set that the
    /// screen shows (GST-010), drawn together as [`Subject::LayoutWindow`] draws one, with their layout defaults. No
    /// screen rules run: no characters, scenes, server entries or overlays.
    FrontScreen {
        screen: String,
        /// The layout set; `None` is the profile's default set (GST-010's `front.default_nation`).
        set: Option<u32>,
        /// The UI scale; `None` is the profile's `ui.scale` default.
        ui_scale: Option<f64>,
    },
}

/// A character's look (ENG-160): the character asset, then the parts and plugs that replace its authored ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// The character descriptor asset.
    pub character: AssetId,
    /// Part slots and the part asset each one wears; `None` empties the slot.
    pub parts: Vec<(String, Option<AssetId>)>,
    /// Plug slots and whether each one is shown.
    pub plugs: Vec<(String, bool)>,
    /// The clip the character plays; `None` keeps the descriptor's default.
    pub clip: Option<Clip>,
}

impl Look {
    /// The character as authored.
    pub fn new(character: AssetId) -> Self {
        Self {
            character,
            parts: Vec::new(),
            plugs: Vec::new(),
            clip: None,
        }
    }
}

/// A clip of a character's clip table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    Index(usize),
    Name(String),
}

/// Where a zone subject is seen from.
#[derive(Debug, Clone, PartialEq)]
pub enum ZoneView {
    /// The zone's own start camera.
    Default,
    /// This camera, which the host may move afterwards.
    Camera(Camera),
    /// ENG-013's fly-through loop: the camera follows the fly-through path over `frames` updates, then starts again.
    FlyThrough { frames: u32 },
}

/// What a viewport shows now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewportState {
    /// No subject.
    Empty,
    /// The subject waits for the next [`Viewport::update`] to start its load, or is loading on the viewport's loader
    /// thread; the subject shown before stays drawn until it is ready.
    Loading,
    /// The subject is loaded and drawn.
    Ready,
    /// The subject failed to load, tick or draw; nothing of it is drawn.
    Failed(ViewportError),
}

/// Why a subject could not be shown or a reload not applied (ENG-160, ENG-161).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ViewportError {
    /// An asset, zone or window the subject names is not in the package.
    #[error("{0}")]
    Missing(String),
    /// An asset the subject needs failed to read, decode or validate, or is of the wrong kind.
    #[error("{0}")]
    Load(String),
    /// The viewport does not support this subject or operation yet.
    #[error("{0}")]
    Unsupported(String),
    /// The GPU work of a frame failed, or the host's target does not fit.
    #[error("{0}")]
    Render(String),
    /// A changed package could not be read again; the viewport keeps the package it had.
    #[error("{0}")]
    Reload(String),
}

impl ViewportError {
    /// An engine load error: a missing prerequisite becomes [`Self::Missing`], anything else [`Self::Load`].
    fn load(error: &(dyn std::error::Error + 'static)) -> Self {
        match error.downcast_ref::<PrerequisiteMissing>() {
            Some(_) => Self::Missing(error.to_string()),
            None => Self::Load(error.to_string()),
        }
    }
}

type EngineError = Box<dyn std::error::Error + Send + Sync>;

fn load_error(error: EngineError) -> ViewportError {
    ViewportError::load(error.as_ref())
}

fn render_error(error: impl std::fmt::Display) -> ViewportError {
    ViewportError::Render(error.to_string())
}

/// A rectangle of the host's target, in physical pixels from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewportRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What a [`Viewport`] is made from.
pub struct ViewportConfig {
    /// The opened package: a folder package (which [`Viewport::reload`] reads again) or a packed release.
    pub package: OpenedPackage,
    /// The package limits a folder package is read again with.
    pub limits: Limits,
    /// The package's runtime profile; `None` loads it from the package with [`Self::profile_overrides`].
    pub profile: Option<RuntimeProfile>,
    /// Profile overrides (`--profile-set` style `key=value` lines) applied whenever the profile is loaded.
    pub profile_overrides: Vec<String>,
    /// The render settings: texture quality, multisampling, brightness, upload budget and the first resolution.
    pub render_settings: RenderSettings,
    /// The format of the host targets [`Viewport::render`] draws into.
    pub target_format: wgpu::TextureFormat,
    /// The package's zones table, when the host already read it (for instance with
    /// `cs_engine::scene::zones_for_release`): the viewport uses it as given and does not read the package's. `None`
    /// reads it on the viewport's preparation thread. A later package change reads the new package's table.
    pub zones: Option<Arc<Zones>>,
    /// Where the viewport reports the warnings of the loads it makes (ENG-164): with `Some(sink)`, each warning of
    /// the runtime profile it loads (a quest without a step 1, for one) and of the folder package it reads again on a
    /// [`Viewport::reload`] goes to [`ProgressSink::diagnostic`] as `warning: <message>`, on the viewport's
    /// preparation thread, and none to standard error; a reload's folder read also reports its start, phases and
    /// asset counts, as [`crate::package::open_folder_with`] does. `None` prints them to standard error. A profile
    /// the host loads itself ([`Self::profile`], [`Viewport::replace_package`]) reports where the host's load does.
    pub sink: Option<Arc<dyn ProgressSink>>,
}

impl std::fmt::Debug for ViewportConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewportConfig")
            .field("package", &self.package)
            .field("limits", &self.limits)
            .field("profile", &self.profile)
            .field("profile_overrides", &self.profile_overrides)
            .field("render_settings", &self.render_settings)
            .field("target_format", &self.target_format)
            .field("zones", &self.zones)
            .field("sink", &self.sink.as_ref().map(|_| "ProgressSink"))
            .finish()
    }
}

impl ViewportConfig {
    /// A configuration with the viewer's default render settings and package limits.
    pub fn new(package: OpenedPackage, target_format: wgpu::TextureFormat) -> Result<Self, ViewportError> {
        Ok(Self {
            package,
            limits: Limits::default(),
            profile: None,
            profile_overrides: Vec::new(),
            render_settings: default_render_settings()?,
            target_format,
            zones: None,
            sink: None,
        })
    }
}

/// The viewer's default render settings: its configuration schema's defaults.
pub fn default_render_settings() -> Result<RenderSettings, ViewportError> {
    let config = crate::config::registry()
        .map_err(|error| ViewportError::Load(error.to_string()))?
        .load_with_env(cs_platform::config::LoadOptions::default(), &BTreeMap::new(), &[])
        .map_err(|error| ViewportError::Load(error.to_string()))?;
    Ok(crate::config::ViewerSettings::from_config(&config)
        .map_err(|error| ViewportError::Load(error.to_string()))?
        .render_settings())
}

/// The engine scene state behind a viewport, for a host that drives it directly (the `cs-viewer` program's panels).
#[derive(Debug)]
pub struct ViewportParts<'a> {
    pub assets: &'a mut Assets,
    pub zones: Option<&'a Zones>,
    pub camera: &'a mut Camera,
    pub debug: &'a mut DebugViews,
    /// The model or character shown, if any.
    pub object: Option<&'a mut Object>,
    /// The zone shown, if any.
    pub world: Option<&'a mut WorldScene>,
}

/// One frame's draws, recorded for a host that presents them into its own scene pass (the working colour format
/// and sample count of the viewport's render options) instead of calling [`Viewport::render`].
pub struct ViewportFrame {
    scene: Option<PreparedScene>,
    ui: Option<PreparedUi>,
    stats: FrameStats,
}

impl std::fmt::Debug for ViewportFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewportFrame")
            .field("scene", &self.scene.is_some())
            .field("ui", &self.ui.is_some())
            .field("stats", &self.stats)
            .finish()
    }
}

impl ViewportFrame {
    /// A frame of a scene the host prepared itself (the windowed viewer's stage).
    pub(crate) fn from_scene(scene: PreparedScene) -> Self {
        Self {
            stats: scene.stats(),
            scene: Some(scene),
            ui: None,
        }
    }

    /// The frame's render statistics (ENG-121).
    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    /// Submits the recorded scene and draws it, then the UI, into `pass`.
    pub fn draw(self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(scene) = self.scene {
            scene.present(pass);
        }
        if let Some(ui) = &self.ui {
            ui.draw(pass);
        }
    }
}

#[derive(Debug, Clone)]
struct Pending {
    subject: Subject,
    /// Frame the camera on the loaded subject.
    frame_camera: bool,
    /// A new subject, not the current one loaded again after a reload: a zone's camera view applies.
    fresh: bool,
}

#[derive(Debug, Clone, Copy)]
struct FlyThrough {
    frame: u32,
    frames: u32,
}

struct WorldState {
    world: WorldScene,
    fly: Option<FlyThrough>,
}

enum Scene {
    None,
    Object(Box<ObjectScene>),
    World(Box<WorldState>),
    Layout(Box<layout::LayoutScene>),
    Effect(Box<EffectSubject>),
}

impl Scene {
    fn label(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Object(_) => "object",
            Self::World(_) => "zone",
            Self::Layout(_) => "layout",
            Self::Effect(_) => "effect",
        }
    }
}

/// A failed load, with the scene shown before it when the load left it intact.
type LoadFailure = (ViewportError, Scene);

/// Why a viewport has no dressing tables before its package is prepared.
const UNPREPARED_TABLES: &str = "the viewport's package is not prepared";

/// The name of a viewport's loader thread.
const LOADER_THREAD: &str = "cs-viewport-load";

/// A test's stand-in for a slow load: called on the loader thread with the subject before it loads.
#[cfg(test)]
pub(crate) type LoadHook = Arc<dyn Fn(&Subject) + Send + Sync>;

/// A load handed to the loader thread.
#[derive(Debug)]
struct InFlight {
    generation: u64,
    pending: Pending,
    /// The step the load is at, which the loader thread reports.
    progress: Progress,
}

/// What the host set on the viewport's caches that fresh caches for a new subject keep: the texture qualities
/// (SET-021), the presentation seed (ENG-100), the effect serial counter (FXR-004) and the host's runtime textures.
struct Carried {
    overall: Quality,
    groups: TextureGroups,
    presentation_seed: u64,
    effect_serials: EffectSerials,
    runtime_textures: BTreeMap<String, wgpu::TextureView>,
}

impl Carried {
    fn of(assets: &Assets) -> Self {
        Self {
            overall: assets.textures.quality(),
            groups: assets.texture_groups,
            presentation_seed: assets.presentation_seed,
            effect_serials: assets.effect_serials.clone(),
            runtime_textures: assets.runtime_textures.clone(),
        }
    }

    fn apply(self, assets: &mut Assets) {
        assets.set_texture_quality(self.overall, self.groups);
        assets.presentation_seed = self.presentation_seed;
        assets.effect_serials = self.effect_serials;
        assets.runtime_textures = self.runtime_textures;
    }
}

/// A subject's load on the loader thread, with everything it loads with, owned: the package's view and profile to
/// build fresh caches from, its zones and the render settings, and the camera at the time it started.
struct Job {
    generation: u64,
    pending: Pending,
    gpu: GpuDevice,
    options: RenderOptions,
    settings: RenderSettings,
    resolution: PixelSize,
    camera: Camera,
    zones: Option<Arc<Zones>>,
    zones_error: Option<String>,
    dressing: Tables,
    resolver: Arc<Resolver>,
    profile: RuntimeProfile,
    carried: Carried,
    progress: Progress,
    #[cfg(test)]
    hook: Option<LoadHook>,
}

/// The package's looks and item tables for dressed subjects (ENG-165), opened on the preparation thread, or why
/// they did not open.
type Tables = Result<Arc<DressingTables>, String>;

/// A loaded subject: its scene, the caches it was loaded into, and the camera the load framed, if it moved it.
struct LoadedScene {
    // Declared first, so the scene drops before the caches it holds handles into.
    scene: Scene,
    assets: Assets,
    camera: Option<Camera>,
}

/// A finished load, sent back to the frame thread.
struct Loaded {
    generation: u64,
    result: Result<LoadedScene, ViewportError>,
}

impl Job {
    /// Runs the load unless a newer subject replaced it, before or after it ran (its result is then dropped here).
    /// A panic in a loader fails the load.
    fn run(self, latest: &AtomicU64) -> Option<Loaded> {
        let generation = self.generation;
        let current = || latest.load(Ordering::Acquire) == generation;
        let result = match catch_unwind(AssertUnwindSafe(|| self.load(&current))) {
            Ok(None) => return None,
            Ok(Some(result)) => result,
            Err(panic) => Err(ViewportError::Load(format!(
                "the subject's load stopped: {}",
                panic_message(panic.as_ref())
            ))),
        };
        current().then_some(Loaded { generation, result })
    }

    fn load(self, current: &dyn Fn() -> bool) -> Option<Result<LoadedScene, ViewportError>> {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            hook(&self.pending.subject);
        }
        if !current() {
            return None;
        }
        let Self {
            pending,
            gpu,
            options,
            settings,
            resolution,
            camera,
            zones,
            zones_error,
            dressing,
            resolver,
            profile,
            carried,
            progress,
            ..
        } = self;
        let loaded = Assets::new(gpu.clone(), resolver, profile, &settings)
            .map_err(load_error)
            .and_then(|mut assets| {
                carried.apply(&mut assets);
                progress.observe(&mut assets.textures);
                let mut framed = camera.clone();
                let scene = Loader {
                    gpu: &gpu,
                    options,
                    settings: &settings,
                    resolution,
                    zones: zones.as_deref(),
                    zones_error: zones_error.as_deref(),
                    dressing: dressing.as_deref().map_err(String::as_str),
                    assets: &mut assets,
                    camera: &mut framed,
                    progress: Some(&progress),
                }
                .load(&pending, Scene::None)
                .map_err(|(error, _)| error)?;
                // The caches go to the host's thread, where nothing reads this load's step.
                Progress::unobserve(&mut assets.textures);
                Ok(LoadedScene {
                    scene,
                    assets,
                    camera: (pending.frame_camera || framed != camera).then_some(framed),
                })
            });
        Some(loaded)
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("a panic")
}

/// The viewport's loader thread (started with its first load): it runs the newest job it was sent, skipping any a
/// newer one replaced, and sends each result back. It ends when the viewport drops.
struct LoaderThread {
    jobs: mpsc::Sender<Job>,
    results: mpsc::Receiver<Loaded>,
}

impl LoaderThread {
    fn spawn(latest: Arc<AtomicU64>) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (done, results) = mpsc::channel();
        std::thread::Builder::new()
            .name(LOADER_THREAD.to_owned())
            .spawn(move || {
                while let Ok(mut job) = queue.recv() {
                    while let Ok(newer) = queue.try_recv() {
                        job = newer;
                    }
                    if let Some(loaded) = job.run(&latest)
                        && done.send(loaded).is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self { jobs, results })
    }
}

/// A package preparation running on its own thread.
struct Preparing {
    results: mpsc::Receiver<Outcome>,
    /// The state a package change that keeps the package returns to, when no newer subject waits.
    before: ViewportState,
    /// The step the preparation is at, which its thread reports.
    progress: Progress,
}

/// Draws one subject of an opened package (ENG-160). See the module documentation for the host contract.
///
/// While it is [`ViewportState::Loading`], [`Self::waiting_on`] says what it waits on (ENG-160, Q-1855), as a
/// [`LoadStep`]: the package being prepared ([`LoadStep::Preparing`]), its runtime profile ([`LoadStep::Profile`]),
/// the renderer ([`LoadStep::Renderer`]), an asset of the subject by its ID ([`LoadStep::Subject`]) or the subject's
/// textures with the count still pending ([`LoadStep::Textures`]), so a host can show it (CONV-056); and
/// [`Self::cancel_load`] drops the running load and returns to the subject it had ready, or to empty, without
/// waiting for the viewport's threads.
pub struct Viewport {
    gpu: GpuDevice,
    /// The render options drawn with: the placeholder's until the package's renderer is prepared.
    options: RenderOptions,
    settings: RenderSettings,
    target_format: wgpu::TextureFormat,
    origin: PackageOrigin,
    limits: Limits,
    profile_overrides: Vec<String>,
    /// Where the preparations report their load warnings ([`ViewportConfig::sink`]).
    sink: Option<Arc<dyn ProgressSink>>,
    /// The package's view: the one the host opened until a changed package is applied.
    resolver: Arc<Resolver>,
    /// The package's caches, once prepared.
    assets: Option<Assets>,
    /// The scene renderer, once prepared.
    renderer: Option<SceneRenderer>,
    /// The package preparation running, if any.
    preparing: Option<Preparing>,
    /// Why the package did not prepare, while the viewport has none.
    prepare_error: Option<ViewportError>,
    zones: Option<Arc<Zones>>,
    zones_error: Option<String>,
    /// The package's looks and item tables for dressed subjects, once prepared.
    dressing: Tables,
    camera: Camera,
    debug: DebugViews,
    grid: i32,
    resolution: PixelSize,
    subject: Option<Subject>,
    /// The subject of the scene drawn now.
    shown: Option<Subject>,
    /// A subject waiting for the next update to start its load.
    pending: Option<Pending>,
    /// The load running on the loader thread.
    loading: Option<InFlight>,
    /// The generation of the newest load; a load of an older one is discarded.
    latest: Arc<AtomicU64>,
    loader: Option<LoaderThread>,
    state: ViewportState,
    scene: Scene,
    /// Time ticked since the last draw: the texture animation clocks' step.
    undrawn: Duration,
    compose: compose::Compose,
    #[cfg(test)]
    load_hook: Option<LoadHook>,
    #[cfg(test)]
    prepare_hook: Option<prepare::PrepareHook>,
    #[cfg(test)]
    step_hook: Option<StepHook>,
}

impl std::fmt::Debug for Viewport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Viewport")
            .field("origin", &self.origin)
            .field("resolution", &self.resolution)
            .field("subject", &self.subject)
            .field("state", &self.state)
            .field("preparing", &self.preparing.is_some())
            .field(
                "loading",
                &self.loading.as_ref().map(|loading| &loading.pending.subject),
            )
            .field("scene", &self.scene.label())
            .finish_non_exhaustive()
    }
}

impl Viewport {
    /// A viewport on the host's device for `config`'s package, with no subject. Its resolution starts at the
    /// render settings' resolution.
    ///
    /// It returns at once, [`ViewportState::Loading`], and prepares the package on a thread of its own (see the
    /// module documentation); only the placeholder's final pass is made here, which reads no file. A package that
    /// does not prepare leaves the viewport [`ViewportState::Failed`]. The only error returned here is a
    /// preparation thread that does not start.
    pub fn new(gpu: &GpuDevice, config: ViewportConfig) -> Result<Self, ViewportError> {
        Self::create(
            gpu,
            config,
            #[cfg(test)]
            None,
            #[cfg(test)]
            None,
        )
    }

    /// As [`Self::new`], with a hook the preparation thread calls before it reads anything (a test's slow package).
    #[cfg(all(test, feature = "gpu"))]
    pub(crate) fn with_prepare_hook(
        gpu: &GpuDevice,
        config: ViewportConfig,
        hook: prepare::PrepareHook,
    ) -> Result<Self, ViewportError> {
        Self::create(gpu, config, Some(hook), None)
    }

    /// As [`Self::with_prepare_hook`], with a hook every preparation and load calls with each step it reports.
    #[cfg(all(test, feature = "gpu"))]
    pub(crate) fn with_hooks(
        gpu: &GpuDevice,
        config: ViewportConfig,
        prepare_hook: prepare::PrepareHook,
        step_hook: StepHook,
    ) -> Result<Self, ViewportError> {
        Self::create(gpu, config, Some(prepare_hook), Some(step_hook))
    }

    fn create(
        gpu: &GpuDevice,
        config: ViewportConfig,
        #[cfg(test)] prepare_hook: Option<prepare::PrepareHook>,
        #[cfg(test)] step_hook: Option<StepHook>,
    ) -> Result<Self, ViewportError> {
        // The placeholder draws with the default profile's options until the package's renderer is prepared.
        let options = config.render_settings.render_options(ProfileSettings::default());
        let compose = compose::Compose::new(gpu, options, config.target_format);
        let mut viewport = Self {
            gpu: gpu.clone(),
            options,
            resolution: config.render_settings.resolution,
            settings: config.render_settings,
            target_format: config.target_format,
            origin: config.package.origin,
            limits: config.limits,
            profile_overrides: config.profile_overrides,
            sink: config.sink,
            resolver: Arc::clone(&config.package.resolver),
            assets: None,
            renderer: None,
            preparing: None,
            prepare_error: None,
            zones: None,
            zones_error: None,
            dressing: Err(UNPREPARED_TABLES.to_owned()),
            camera: Camera::default(),
            debug: DebugViews::default(),
            grid: 20,
            subject: None,
            shown: None,
            pending: None,
            loading: None,
            latest: Arc::new(AtomicU64::new(0)),
            loader: None,
            state: ViewportState::Loading,
            scene: Scene::None,
            undrawn: Duration::ZERO,
            compose,
            #[cfg(test)]
            load_hook: None,
            #[cfg(test)]
            prepare_hook,
            #[cfg(test)]
            step_hook,
        };
        viewport.prepare(
            Source::Opened {
                resolver: config.package.resolver,
                profile: config.profile.map(Box::new),
            },
            config.zones,
        )?;
        Ok(viewport)
    }

    /// Starts preparing the package from `source` on a thread of its own, replacing a preparation running. A subject
    /// load running from the old package is discarded and its subject waits for the new one; a subject set and not
    /// waiting is loaded again into the new package's caches there.
    fn prepare(&mut self, source: Source, zones: Option<Arc<Zones>>) -> Result<(), ViewportError> {
        if let Some(loading) = self.loading.take() {
            self.supersede();
            self.pending.get_or_insert(loading.pending);
        }
        let again = match (&self.pending, &self.subject) {
            (None, Some(subject)) => Some(prepare::Again {
                pending: Pending {
                    subject: subject.clone(),
                    frame_camera: false,
                    fresh: false,
                },
                camera: self.camera.clone(),
                resolution: self.resolution,
            }),
            _ => None,
        };
        let progress = Progress::new(
            Some(LoadStep::Preparing),
            #[cfg(test)]
            self.step_hook.clone(),
        );
        let preparation = Preparation {
            source,
            overrides: self.profile_overrides.clone(),
            sink: self.sink.clone(),
            zones,
            gpu: self.gpu.clone(),
            settings: self.settings.clone(),
            target_format: self.target_format,
            options: self.renderer.is_some().then_some(self.options),
            carried: self.assets.as_ref().map(Carried::of),
            again,
            change: self.assets.is_some(),
            progress: progress.clone(),
            #[cfg(test)]
            hook: self.prepare_hook.clone(),
        };
        let results = preparation.spawn().map_err(|error| {
            ViewportError::Load(format!(
                "the viewport's preparation thread did not start: {error}"
            ))
        })?;
        let before = match self.preparing.take() {
            Some(replaced) => replaced.before,
            None => self.state.clone(),
        };
        self.preparing = Some(Preparing {
            results,
            before,
            progress,
        });
        self.state = ViewportState::Loading;
        Ok(())
    }

    /// Whether the package is being prepared (creation, [`Self::replace_package`], [`Self::reload`]).
    pub fn is_preparing(&self) -> bool {
        self.preparing.is_some()
    }

    /// Waits up to `timeout` for the package's preparation to finish and applies it, for a host without a frame
    /// loop; the update that found it would have returned the same result. `Ok` at once when nothing is being
    /// prepared; an error when the time ran out (the preparation goes on, [`Self::is_preparing`]).
    pub fn wait_prepared(&mut self, timeout: Duration) -> Result<(), ViewportError> {
        if self.preparing.is_none() {
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        self.receive_prepared(Some(deadline)).unwrap_or_else(|| {
            Err(ViewportError::Load(format!(
                "the viewport's package was not prepared in {timeout:?}"
            )))
        })
    }

    /// Applies the running preparation if it has finished, waiting for it until `deadline` if one is given. `None`
    /// when none finished.
    fn receive_prepared(&mut self, deadline: Option<Instant>) -> Option<Result<(), ViewportError>> {
        let preparing = self.preparing.as_ref()?;
        let stopped = || ViewportError::Load("the viewport's preparation thread stopped".to_owned());
        let outcome = match deadline {
            None => match preparing.results.try_recv() {
                Ok(outcome) => outcome,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => Outcome::Failed(stopped()),
            },
            Some(deadline) => {
                match preparing
                    .results
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(outcome) => outcome,
                    Err(mpsc::RecvTimeoutError::Timeout) => return None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => Outcome::Failed(stopped()),
                }
            }
        };
        let before = self.preparing.take().map(|preparing| preparing.before)?;
        Some(self.apply_preparation(outcome, before))
    }

    /// Applies a finished preparation (see the module documentation).
    fn apply_preparation(&mut self, outcome: Outcome, before: ViewportState) -> Result<(), ViewportError> {
        match outcome {
            Outcome::Unchanged => {
                self.settle(before);
                Ok(())
            }
            Outcome::Failed(error) if self.assets.is_some() => {
                tracing::warn!(%error, "viewport package change failed; the package shown before is kept");
                self.settle(before);
                Err(error)
            }
            Outcome::Failed(error) => {
                tracing::warn!(%error, "viewport package failed");
                self.pending = None;
                self.shown = None;
                self.prepare_error = Some(error.clone());
                self.state = ViewportState::Failed(error.clone());
                Err(error)
            }
            Outcome::Prepared(prepared) => self.apply_prepared(*prepared, before),
        }
    }

    fn apply_prepared(&mut self, prepared: Prepared, before: ViewportState) -> Result<(), ViewportError> {
        let Prepared {
            resolver,
            loaded,
            subject,
            zones,
            zones_error,
            dressing,
            drawing,
        } = prepared;
        // The subject loaded again is still wanted unless the host set another or cleared it meanwhile.
        let wanted = self.pending.is_none() && self.subject.is_some();
        if wanted
            && let Some(Err(error)) = &subject
            && !matches!(self.scene, Scene::None)
        {
            // A subject shown before that no longer loads from the changed package keeps the old package.
            let error = ViewportError::Reload(error.to_string());
            tracing::warn!(%error, "viewport package change failed; the package shown before is kept");
            drop(loaded);
            self.settle(before);
            return Err(error);
        }
        let LoadedScene {
            scene,
            assets,
            camera,
        } = loaded;
        let old_resolver = std::mem::replace(&mut self.resolver, resolver);
        let old_scene = std::mem::replace(&mut self.scene, Scene::None);
        let old_assets = self.assets.replace(assets);
        self.zones = zones;
        self.zones_error = zones_error;
        self.dressing = dressing;
        if let Some(drawing) = drawing {
            self.options = drawing.options;
            self.renderer = Some(drawing.renderer);
            self.compose = drawing.compose;
        }
        self.prepare_error = None;
        if old_assets.is_some() {
            crate::reload::log_changes(&old_resolver, &self.resolver);
        }
        // The old scene holds handles into the old caches: it goes first.
        drop(old_scene);
        drop(old_assets);
        match subject {
            Some(Ok(())) if wanted => {
                self.scene = scene;
                if let Some(camera) = camera {
                    self.camera = camera;
                }
                self.shown.clone_from(&self.subject);
                self.state = ViewportState::Ready;
                Ok(())
            }
            Some(Err(error)) if wanted => {
                tracing::warn!(%error, "viewport subject failed");
                self.shown = None;
                self.state = ViewportState::Failed(error.clone());
                Err(error)
            }
            _ => {
                drop(scene);
                self.shown = None;
                self.settle(before);
                Ok(())
            }
        }
    }

    /// The state after a preparation that left the subject as it was: loading a subject that waits, empty without a
    /// subject, else what it was before the preparation.
    fn settle(&mut self, before: ViewportState) {
        self.state = if self.pending.is_some() {
            ViewportState::Loading
        } else if self.subject.is_none() {
            ViewportState::Empty
        } else {
            before
        };
    }

    /// Shows `subject`, with the camera framed on it, once its load (started by the next [`Self::update`]) is done; a
    /// camera the host moves meanwhile is then framed.
    /// The current subject stays drawn until then. A subject set again replaces this one: if its load has not
    /// started it never does, and a running load's result is discarded.
    pub fn set_subject(&mut self, subject: Subject) {
        self.queue(subject, true);
    }

    /// As [`Self::set_subject`], keeping the camera where it is.
    pub fn set_subject_keep_camera(&mut self, subject: Subject) {
        self.queue(subject, false);
    }

    fn queue(&mut self, subject: Subject, frame_camera: bool) {
        self.supersede();
        self.subject = Some(subject.clone());
        self.pending = Some(Pending {
            subject,
            frame_camera,
            fresh: true,
        });
        self.state = ViewportState::Loading;
    }

    /// Shows nothing; a running load's result is discarded.
    pub fn clear(&mut self) {
        self.supersede();
        self.subject = None;
        self.shown = None;
        self.pending = None;
        self.scene = Scene::None;
        self.state = if self.preparing.is_some() {
            ViewportState::Loading
        } else {
            ViewportState::Empty
        };
    }

    /// Makes every load started so far out of date: its result is discarded.
    fn supersede(&mut self) -> u64 {
        self.loading = None;
        self.latest.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Sets a hook the loader thread calls with each subject before it loads it (a test's slow load).
    #[cfg(all(test, feature = "gpu"))]
    pub(crate) fn set_load_hook(&mut self, hook: Option<LoadHook>) {
        self.load_hook = hook;
    }

    /// Sets a hook the preparation thread calls before it reads a changed package (a test's slow package).
    #[cfg(all(test, feature = "gpu"))]
    pub(crate) fn set_prepare_hook(&mut self, hook: Option<prepare::PrepareHook>) {
        self.prepare_hook = hook;
    }

    /// The subject shown or loading.
    pub fn subject(&self) -> Option<&Subject> {
        self.subject.as_ref()
    }

    /// Whether the subject is loading, ready or failed.
    pub fn state(&self) -> &ViewportState {
        &self.state
    }

    /// What the viewport waits on while it is [`ViewportState::Loading`] (ENG-160, Q-1855), for a host to show
    /// ("still loading the preview: waiting on ..."); cheap enough to read every frame. `None` whenever the state is
    /// not [`ViewportState::Loading`].
    ///
    /// While the package is prepared (creation, [`Self::replace_package`], [`Self::reload`]) it is the
    /// preparation's step, also when a subject was set meanwhile, which waits for it: [`LoadStep::Preparing`],
    /// [`LoadStep::Profile`], [`LoadStep::Renderer`], and on a package change the subject loaded again into the new
    /// caches ([`LoadStep::Subject`], [`LoadStep::Textures`]). Then it is the subject's load: the first asset it
    /// reads while it waits for the next [`Self::update`] to start, then each asset it reads ([`LoadStep::Subject`])
    /// and the textures it waits for ([`LoadStep::Textures`]). A step of a load or preparation that was replaced or
    /// cancelled never shows. It is also `None` for the moment a zone subject the zones table does not have waits to
    /// start; that load fails at once.
    pub fn waiting_on(&self) -> Option<LoadStep> {
        if self.state != ViewportState::Loading {
            return None;
        }
        if let Some(preparing) = &self.preparing {
            return preparing.progress.step();
        }
        if let Some(pending) = &self.pending {
            return subject_step(
                &pending.subject,
                self.zones.as_deref(),
                self.dressing.as_deref().ok(),
            );
        }
        self.loading.as_ref().and_then(|loading| loading.progress.step())
    }

    /// Cancels the running load (ENG-160, Q-1855): a subject waiting for its load or loading on the loader thread,
    /// and a package being prepared. It returns at once, never waiting for the viewport's threads: a load running
    /// there is discarded (its result is dropped when it ends, as a replaced load's is), and a preparation is
    /// detached (its result is dropped, and the package it read is never applied).
    ///
    /// The viewport returns to the last subject it had ready, which stays drawn: it is [`ViewportState::Ready`] and
    /// [`Self::subject`] names it. With none ready it is [`ViewportState::Empty`] with no subject. A cancelled package
    /// change ([`Self::replace_package`], [`Self::reload`]) keeps the package and subject held before. A cancelled
    /// first preparation (of [`Self::new`]) leaves the viewport without a package: a subject set later fails with
    /// [`ViewportError::Load`] saying so, until [`Self::replace_package`] prepares one. With nothing loading it
    /// changes nothing.
    pub fn cancel_load(&mut self) {
        if self.preparing.is_none() && self.pending.is_none() && self.loading.is_none() {
            return;
        }
        self.supersede();
        self.pending = None;
        if self.preparing.take().is_some() && self.assets.is_none() {
            self.prepare_error = Some(ViewportError::Load(
                "the viewport's package preparation was cancelled".to_owned(),
            ));
        }
        self.subject.clone_from(&self.shown);
        self.state = if self.shown.is_some() {
            ViewportState::Ready
        } else {
            ViewportState::Empty
        };
    }

    /// The resolution the subject is drawn at; layouts are laid out at it.
    pub fn resolution(&self) -> PixelSize {
        self.resolution
    }

    /// Draws at `size` from the next frame on.
    pub fn set_resolution(&mut self, size: PixelSize) {
        self.resolution = size;
    }

    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// The camera, to move directly.
    pub fn camera_mut(&mut self) -> &mut Camera {
        &mut self.camera
    }

    /// Moves the camera to `camera`.
    pub fn set_camera(&mut self, camera: Camera) {
        self.camera = camera;
    }

    /// Turns the camera by `yaw` and `pitch` radians, about its target in orbit mode.
    pub fn orbit(&mut self, yaw: f32, pitch: f32) {
        self.camera.rotate(yaw, pitch);
    }

    /// Moves the camera sideways and up by a drag of `dx` and `dy` pixels.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.camera.pan(dx, dy);
    }

    /// Moves the camera towards (positive) or away from its target by wheel steps.
    pub fn zoom(&mut self, steps: f32) {
        self.camera.zoom(steps);
    }

    /// Turns a model or character subject to `radians` about +Y; other subjects ignore it.
    pub fn set_heading(&mut self, radians: f32) {
        if let Scene::Object(scene) = &mut self.scene {
            scene.object.placement.heading = radians;
        }
    }

    /// The bounds of the subject shown: a model or character subject's as authored at the origin; an effect's, the
    /// world box around everything one loop of it draws, grown by a 10 % margin, or the default 2 m box at the origin
    /// when it draws nothing ([`Self::effect_visibility`]). `None` for other subjects and with none shown.
    pub fn bounds(&self) -> Option<Aabb> {
        match &self.scene {
            Scene::Object(scene) => Some(scene.object.preview.bounds()),
            Scene::Effect(effect) => Some(effect.bounds),
            _ => None,
        }
    }

    /// The registry windows a layout subject (a layout window, the HUD or a front-end screen) draws, by name in draw
    /// order (for the whole HUD set, the `hides_others` windows first, Q-2226); `None` for other subjects or before the
    /// subject has loaded (ENG-160, Q-2220).
    pub fn layout_windows(&self) -> Option<&[String]> {
        match &self.scene {
            Scene::Layout(layout) => Some(layout.window_names()),
            _ => None,
        }
    }

    /// Whether the effect subject shown draws anything over one loop (ENG-160), for a host to show:
    /// [`EffectVisibility::NothingDrawn`] gives the reason when nothing draws (no parts, no part starting before the
    /// effect's life ends, only empty frames the profile skips, or every part hidden or transparent throughout), which
    /// is then framed by a default box.
    /// `None` when the subject shown is not an effect. Cheap enough to read every frame.
    pub fn effect_visibility(&self) -> Option<EffectVisibility> {
        match &self.scene {
            Scene::Effect(effect) => Some(effect.visibility),
            _ => None,
        }
    }

    /// Frames the camera on the subject: a zone's start camera, a model's bounds, an effect's loop bounds
    /// ([`Self::bounds`]), or a default box.
    pub fn frame_subject(&mut self) -> Result<(), ViewportError> {
        match &self.scene {
            Scene::World(state) => state.world.reset_camera(&mut self.camera).map_err(load_error),
            Scene::Object(scene) => {
                self.camera.frame_bounds(scene.object.preview.bounds());
                Ok(())
            }
            Scene::Effect(effect) => {
                self.camera.frame_bounds(effect.bounds);
                Ok(())
            }
            _ => {
                self.camera.frame_bounds(default_bounds());
                Ok(())
            }
        }
    }

    /// The debug views the subject is drawn with.
    pub fn debug_mut(&mut self) -> &mut DebugViews {
        &mut self.debug
    }

    /// The half extent of the debug grid, in metres.
    pub fn set_grid_half_extent(&mut self, half_extent: i32) {
        self.grid = half_extent;
    }

    /// The package's resolved view: the one the host opened, then each changed package once it is applied.
    pub fn resolver(&self) -> &Arc<Resolver> {
        &self.resolver
    }

    /// The package's zones table; `None` while the package is prepared, when it has none or when it did not open
    /// ([`Self::zones_error`]).
    pub fn zones(&self) -> Option<&Zones> {
        self.zones.as_deref()
    }

    /// Why the package's zones table did not open, when it did not.
    pub fn zones_error(&self) -> Option<&str> {
        self.zones_error.as_deref()
    }

    /// The package's caches; `None` until the package is prepared.
    pub fn assets(&self) -> Option<&Assets> {
        self.assets.as_ref()
    }

    /// The render options the viewport's scene and UI passes are made for: the package profile's once the package
    /// is prepared, the default profile's before.
    pub fn options(&self) -> RenderOptions {
        self.options
    }

    /// The zone shown, if the subject is a zone.
    pub fn world(&self) -> Option<&WorldScene> {
        match &self.scene {
            Scene::World(state) => Some(&state.world),
            _ => None,
        }
    }

    /// The model or character shown, if the subject is one.
    pub fn object(&self) -> Option<&Object> {
        match &self.scene {
            Scene::Object(scene) => Some(&scene.object),
            _ => None,
        }
    }

    /// The engine state behind the viewport, borrowed together; `None` until the package is prepared.
    pub fn parts(&mut self) -> Option<ViewportParts<'_>> {
        let assets = self.assets.as_mut()?;
        let (object, world) = match &mut self.scene {
            Scene::Object(scene) => (Some(&mut scene.object), None),
            Scene::World(state) => (None, Some(&mut state.world)),
            _ => (None, None),
        };
        Some(ViewportParts {
            assets,
            zones: self.zones.as_deref(),
            camera: &mut self.camera,
            debug: &mut self.debug,
            object,
            world,
        })
    }

    /// Loads a subject waiting from [`Self::set_subject`] (or loading on the loader thread) now, on the caller's
    /// thread, and returns the state it left; a package being prepared is waited for first. A host with a frame
    /// loop lets [`Self::update`] load it instead.
    pub fn load_pending(&mut self) -> &ViewportState {
        // The previous scene is never kept on failure here, so the result is always reflected in the state.
        let _ = self.load_pending_with(false);
        &self.state
    }

    /// Loads a waiting or loading subject on the caller's thread, into the viewport's own caches; a load running on
    /// the loader thread is discarded. On failure with `keep_on_failure`, a scene the load left intact stays shown
    /// with the subject and state it had, and the error is returned; otherwise the viewport is
    /// [`ViewportState::Failed`].
    pub(crate) fn load_pending_with(&mut self, keep_on_failure: bool) -> Result<(), ViewportError> {
        if let Err(error) = self.wait_prepared(LOAD_TIMEOUT)
            && (self.preparing.is_some() || self.assets.is_none())
        {
            return Err(error);
        }
        if self.assets.is_none() {
            // The package failed to prepare: no subject loads.
            return Err(self.unprepared());
        }
        let Some(pending) = self
            .pending
            .take()
            .or_else(|| self.loading.take().map(|loading| loading.pending))
        else {
            return Ok(());
        };
        self.supersede();
        let previous = std::mem::replace(&mut self.scene, Scene::None);
        let loaded = match self.loader() {
            Some(mut loader) => loader.load(&pending, previous),
            None => Err((self.unprepared(), previous)),
        };
        match loaded {
            Ok(scene) => {
                self.scene = scene;
                self.shown = Some(pending.subject);
                self.state = ViewportState::Ready;
                Ok(())
            }
            Err((error, previous)) if keep_on_failure && !matches!(previous, Scene::None) => {
                self.scene = previous;
                self.subject.clone_from(&self.shown);
                self.state = ViewportState::Ready;
                Err(error)
            }
            Err((error, previous)) => {
                drop(previous);
                tracing::warn!(%error, "viewport subject failed");
                self.shown = None;
                self.state = ViewportState::Failed(error.clone());
                Err(error)
            }
        }
    }

    /// Applies a finished package preparation, starts the load of a waiting subject, or applies a finished one,
    /// else advances the subject shown by `dt`: a character's animation, a zone's stages and effects and a
    /// fly-through's camera, an effect's loop (ENG-013's tick). Neither a preparation nor a load is ever waited for:
    /// while they run on their threads, the subject shown before keeps advancing, and a subject set waits for the
    /// package. The update that applies a preparation or a load does not advance the subject; a failed one is
    /// returned (a failed load or new package leaves the viewport [`ViewportState::Failed`]). A failed tick of a
    /// shown subject drops it and is returned, and leaves the viewport [`ViewportState::Failed`] unless a newer
    /// subject is waiting or loading or the package is being prepared.
    pub fn update(&mut self, dt: Duration) -> Result<(), ViewportError> {
        if let Some(applied) = self.receive_prepared(None) {
            let started = self.start_load().unwrap_or(Ok(()));
            return applied.and(started);
        }
        if let Some(finished) = self.start_load().or_else(|| self.receive(None)) {
            return finished;
        }
        self.undrawn = self.undrawn.saturating_add(dt);
        let ticked = self.tick(dt);
        if let Err(error) = &ticked {
            self.fail(error.clone());
        }
        ticked
    }

    /// Waits for a package being prepared, starts the load of a waiting subject, then waits for the load to finish
    /// and applies it, all within `timeout`, for a host without a frame loop (a test, a headless tool). Returns the
    /// state it left: still [`ViewportState::Loading`] when the time ran out.
    pub fn wait_ready(&mut self, timeout: Duration) -> &ViewportState {
        let deadline = Instant::now() + timeout;
        // A preparation or a subject loaded here leaves its result in the state.
        let _ = self.receive_prepared(Some(deadline));
        let _ = self.start_load();
        while self.loading.is_some() && self.receive(Some(deadline)).is_some() {}
        &self.state
    }

    /// Hands a waiting subject to the loader thread, starting the thread with the first load; a subject waits while
    /// the package is being prepared. Returns the failure when the loader thread cannot take it or the package did
    /// not prepare.
    fn start_load(&mut self) -> Option<Result<(), ViewportError>> {
        if self.preparing.is_some() {
            return None;
        }
        let pending = self.pending.take()?;
        let Some(assets) = self.assets.as_ref() else {
            let error = self.unprepared();
            self.failed_load(error.clone());
            return Some(Err(error));
        };
        let resolver = Arc::clone(&assets.resolver);
        let profile = assets.profile.clone();
        let carried = Carried::of(assets);
        let generation = self.supersede();
        let progress = Progress::new(
            subject_step(
                &pending.subject,
                self.zones.as_deref(),
                self.dressing.as_deref().ok(),
            ),
            #[cfg(test)]
            self.step_hook.clone(),
        );
        if self.loader.is_none() {
            match LoaderThread::spawn(Arc::clone(&self.latest)) {
                Ok(loader) => self.loader = Some(loader),
                Err(error) => {
                    let error =
                        ViewportError::Load(format!("the viewport's loader thread did not start: {error}"));
                    self.failed_load(error.clone());
                    return Some(Err(error));
                }
            }
        }
        let job = Job {
            generation,
            pending: pending.clone(),
            gpu: self.gpu.clone(),
            options: self.options,
            settings: self.settings.clone(),
            resolution: self.resolution,
            camera: self.camera.clone(),
            zones: self.zones.clone(),
            zones_error: self.zones_error.clone(),
            dressing: self.dressing.clone(),
            resolver,
            profile,
            carried,
            progress: progress.clone(),
            #[cfg(test)]
            hook: self.load_hook.clone(),
        };
        let sent = self
            .loader
            .as_ref()
            .is_some_and(|loader| loader.jobs.send(job).is_ok());
        if sent {
            self.loading = Some(InFlight {
                generation,
                pending,
                progress,
            });
            None
        } else {
            self.loader = None;
            let error = ViewportError::Load("the viewport's loader thread stopped".to_owned());
            self.failed_load(error.clone());
            Some(Err(error))
        }
    }

    /// Applies the running load's result if it has finished, waiting for it until `deadline` if one is given.
    /// Results of loads a newer one replaced are dropped. `None` when no load finished.
    fn receive(&mut self, deadline: Option<Instant>) -> Option<Result<(), ViewportError>> {
        let generation = self.loading.as_ref()?.generation;
        let loader = self.loader.as_ref()?;
        loop {
            let received = match deadline {
                None => loader.results.try_recv().map_err(|error| match error {
                    mpsc::TryRecvError::Empty => None,
                    mpsc::TryRecvError::Disconnected => Some(()),
                }),
                Some(deadline) => loader
                    .results
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|error| match error {
                        mpsc::RecvTimeoutError::Timeout => None,
                        mpsc::RecvTimeoutError::Disconnected => Some(()),
                    }),
            };
            match received {
                Ok(loaded) if loaded.generation == generation => return Some(self.finish_load(loaded)),
                Ok(_replaced) => {}
                Err(None) => return None,
                Err(Some(())) => {
                    self.loader = None;
                    let error = ViewportError::Load("the viewport's loader thread stopped".to_owned());
                    self.failed_load(error.clone());
                    return Some(Err(error));
                }
            }
        }
    }

    /// Shows a finished load: its scene and caches replace the ones shown (dropped here), and the camera moves where
    /// the load framed it. A failed load drops the scene shown.
    fn finish_load(&mut self, loaded: Loaded) -> Result<(), ViewportError> {
        let Some(InFlight { pending, .. }) = self.loading.take() else {
            return Ok(());
        };
        match loaded.result {
            Ok(LoadedScene {
                scene,
                assets,
                camera,
            }) => {
                let old_scene = std::mem::replace(&mut self.scene, scene);
                let old_assets = self.assets.replace(assets);
                drop(old_scene);
                drop(old_assets);
                if let Some(camera) = camera {
                    self.camera = camera;
                }
                self.shown = Some(pending.subject);
                self.state = ViewportState::Ready;
                Ok(())
            }
            Err(error) => {
                self.failed_load(error.clone());
                Err(error)
            }
        }
    }

    /// A load that failed: nothing of a subject is drawn, and the viewport is failed with `error`.
    fn failed_load(&mut self, error: ViewportError) {
        tracing::warn!(%error, "viewport subject failed");
        self.loading = None;
        self.scene = Scene::None;
        if let Some(assets) = &mut self.assets {
            assets.prune();
        }
        self.shown = None;
        self.state = ViewportState::Failed(error);
    }

    /// Why no subject loads: the package did not prepare.
    fn unprepared(&self) -> ViewportError {
        self.prepare_error
            .clone()
            .unwrap_or_else(|| ViewportError::Load("the viewport's package is not prepared".to_owned()))
    }

    /// A shown subject that failed to tick or draw: it is dropped, and the viewport is failed unless a newer subject
    /// is waiting or loading. While the package is being prepared the viewport stays loading, and fails after if
    /// the preparation leaves the subject as it was.
    fn fail(&mut self, error: ViewportError) {
        self.scene = Scene::None;
        self.shown = None;
        if let Some(preparing) = &mut self.preparing {
            preparing.before = ViewportState::Failed(error);
        } else if self.pending.is_none() && self.loading.is_none() {
            self.state = ViewportState::Failed(error);
        }
    }

    fn tick(&mut self, dt: Duration) -> Result<(), ViewportError> {
        let size = self.resolution;
        let Some(assets) = &self.assets else {
            return Ok(());
        };
        if size.is_empty() {
            return Ok(());
        }
        match &mut self.scene {
            Scene::None | Scene::Layout(_) => Ok(()),
            Scene::Object(scene) => scene.tick(assets, &mut self.camera, (size, self.debug), dt),
            Scene::World(state) => {
                if let Some(fly) = &mut state.fly {
                    fly.frame = (fly.frame + 1) % fly.frames;
                    self.camera = crate::fly_through::camera_for_frame(&state.world, fly.frame, fly.frames)
                        .map_err(load_error)?;
                }
                tick_scene(
                    assets,
                    &mut self.camera,
                    Some(&mut state.world),
                    &mut [],
                    (size, self.debug),
                    dt,
                )
                .map_err(load_error)
            }
            Scene::Effect(effect) => {
                let scene = &mut effect.scene;
                scene.effects.set_camera(self.camera.effect_camera());
                scene.effects.advance_looping(dt.as_secs_f64());
                Ok(())
            }
        }
    }

    /// Sets the time the next draw advances the texture animation clocks by, in place of the time ticked since the
    /// last draw (the windowed viewer counts it itself).
    pub(crate) fn set_undrawn(&mut self, elapsed: Duration) {
        self.undrawn = elapsed;
    }

    /// Records the frame's draws at the viewport's resolution, for a host presenting them into its own scene pass.
    /// With no subject (or one loading or failed) only the debug grid, if on, is drawn; before the package is
    /// prepared (or when it failed to) nothing is, the placeholder. A failed draw of the subject leaves the viewport
    /// [`ViewportState::Failed`] and is returned; the next frame draws without it.
    pub fn prepare_frame(&mut self) -> Result<ViewportFrame, ViewportError> {
        let size = self.resolution;
        if size.is_empty() {
            return Err(ViewportError::Render(
                "the viewport resolution is empty".to_owned(),
            ));
        }
        let elapsed = std::mem::take(&mut self.undrawn);
        let (Some(renderer), Some(assets)) = (&mut self.renderer, &self.assets) else {
            return Ok(ViewportFrame {
                scene: None,
                ui: None,
                stats: FrameStats::default(),
            });
        };
        let prepared = match &mut self.scene {
            Scene::None => {
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                draw_preview(renderer, size, assets, &mut [], &view, self.grid)
                    .map(|scene| (Some(scene), None))
                    .map_err(render_error)
            }
            Scene::Object(scene) => {
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                scene
                    .prepare(
                        renderer,
                        size,
                        assets,
                        self.options,
                        (&self.camera, &view),
                        self.grid,
                    )
                    .map(|scene| (Some(scene), None))
            }
            Scene::World(state) => draw_world(&mut state.world, size, assets, &mut self.camera)
                .map(|scene| (Some(scene), None))
                .map_err(render_error),
            Scene::Layout(layout) => layout.prepare(size).map(|ui| (None, Some(ui))),
            Scene::Effect(effect) => {
                let scene = &mut effect.scene;
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                scene.effects.set_camera(self.camera.effect_camera());
                scene
                    .resize(assets, self.options, size)
                    .and_then(|()| scene.prepare(assets, &mut [], &view))
                    .map(|scene| (Some(scene), None))
                    .map_err(render_error)
            }
        };
        match prepared {
            Ok((scene, ui)) => Ok(ViewportFrame {
                stats: scene.as_ref().map(PreparedScene::stats).unwrap_or_default(),
                scene,
                ui,
            }),
            Err(error) => {
                if !matches!(self.scene, Scene::None) {
                    self.fail(error.clone());
                }
                Err(error)
            }
        }
    }

    /// Draws the subject at the viewport's resolution into `rect` of `target` (scaled to fit), keeping the rest
    /// of the target. `target` must be a single-sampled render attachment of the viewport's target format.
    pub fn render(&mut self, target: &wgpu::TextureView, rect: ViewportRect) -> Result<(), ViewportError> {
        if rect.width == 0 || rect.height == 0 {
            return Ok(());
        }
        self.compose.check_target(target, rect)?;
        let frame = self.prepare_frame()?;
        self.compose
            .render(&self.gpu, frame, target, rect, self.resolution)
    }

    /// ENG-161: the host changed the assets `changed` in the package folder. The folder is read again on the
    /// viewport's preparation thread, not the caller's, and, when any of them differs from what the viewport holds,
    /// the subject is loaded again from it as hot reload does (ENG-085): every cache starts over from the new package
    /// view and the camera stays. The viewport is [`ViewportState::Loading`] meanwhile, the subject shown before still
    /// drawn, and a later [`Self::update`] (or [`Self::wait_prepared`]) applies the result. A package that does not
    /// read, or a subject that no longer loads while it was shown, keeps the old package and subject, and that
    /// update returns the error ([`ViewportError::Reload`]); a subject that was not shown fails as any load does.
    /// A packed release cannot change and gives [`ViewportError::Unsupported`] here.
    pub fn reload(&mut self, changed: &[AssetId]) -> Result<(), ViewportError> {
        let PackageOrigin::Folder(folder) = &self.origin else {
            return Err(ViewportError::Unsupported(
                "only a folder package can be reloaded".to_owned(),
            ));
        };
        if changed.is_empty() {
            return Ok(());
        }
        let source = Source::Folder {
            folder: folder.clone(),
            limits: self.limits,
            changed: changed.to_vec(),
            current: Arc::clone(&self.resolver),
        };
        self.prepare(source, None)
    }

    /// Replaces the package view and profile with a rebuilt one (a reloaded folder package), loading the subject
    /// again from it with the camera kept, as [`Self::reload`] does: on the viewport's preparation thread, which
    /// reads the new package's zones table and builds its caches, applied by a later [`Self::update`] (or
    /// [`Self::wait_prepared`]). The only error returned here is a preparation thread that does not start.
    pub fn replace_package(
        &mut self,
        resolver: Arc<Resolver>,
        profile: RuntimeProfile,
    ) -> Result<(), ViewportError> {
        self.prepare(
            Source::Opened {
                resolver,
                profile: Some(Box::new(profile)),
            },
            None,
        )
    }

    /// The viewport's own caches, zones and camera, to load a subject into on the caller's thread; `None` until the
    /// package is prepared.
    fn loader(&mut self) -> Option<Loader<'_>> {
        Some(Loader {
            gpu: &self.gpu,
            options: self.options,
            settings: &self.settings,
            resolution: self.resolution,
            zones: self.zones.as_deref(),
            zones_error: self.zones_error.as_deref(),
            dressing: self.dressing.as_deref().map_err(String::as_str),
            assets: self.assets.as_mut()?,
            camera: &mut self.camera,
            // The host's thread waits for this load: nothing reads its step meanwhile.
            progress: None,
        })
    }
}

/// What a subject loads with: the package's caches, its zones and the render settings, and the camera a load frames
/// or moves. The viewport's own on the caller's thread ([`Viewport::load_pending`]); fresh caches and a copy of the
/// camera on the loader thread and the preparation thread.
struct Loader<'a> {
    gpu: &'a GpuDevice,
    options: RenderOptions,
    settings: &'a RenderSettings,
    resolution: PixelSize,
    zones: Option<&'a Zones>,
    zones_error: Option<&'a str>,
    /// The package's looks and item tables, or why they did not open.
    dressing: Result<&'a DressingTables, &'a str>,
    assets: &'a mut Assets,
    camera: &'a mut Camera,
    /// Where the load reports its steps, on the loader and preparation threads.
    progress: Option<&'a Progress>,
}

impl Loader<'_> {
    /// The load moved on to reading `asset`.
    fn report(&self, asset: &AssetId) {
        if let Some(progress) = self.progress {
            progress.report(LoadStep::Subject { asset: asset.clone() });
        }
    }

    fn kind_of(&self, id: &AssetId) -> Result<AssetKind, ViewportError> {
        self.assets
            .resolver
            .get(id)
            .map(|asset| asset.entry().kind)
            .ok_or_else(|| ViewportError::Missing(format!("{id} is not in the package")))
    }

    fn load(&mut self, pending: &Pending, previous: Scene) -> Result<Scene, LoadFailure> {
        if let Subject::Zone { id, view } = &pending.subject {
            return self.load_zone(*id, view, pending, previous);
        }
        drop(previous);
        self.assets.prune();
        self.load_new(pending).map_err(|error| (error, Scene::None))
    }

    fn load_new(&mut self, pending: &Pending) -> Result<Scene, ViewportError> {
        let scene = match &pending.subject {
            Subject::Model(id) => {
                self.report(id);
                let kind = self.kind_of(id)?;
                let preview = Preview::load(self.assets, id, kind).map_err(load_error)?;
                Scene::Object(Box::new(ObjectScene::new(
                    Object::from(preview),
                    &self.assets.profile.profile,
                )))
            }
            Subject::Character(look) => Scene::Object(Box::new(ObjectScene::new(
                self.load_look(look)?,
                &self.assets.profile.profile,
            ))),
            Subject::Dressed(dressing) => Scene::Object(Box::new(self.load_dressed(dressing)?)),
            Subject::Effect(id) => {
                self.report(id);
                Scene::Effect(Box::new(self.load_effect(id)?))
            }
            Subject::LayoutWindow {
                window,
                set,
                ui_scale,
            } => Scene::Layout(Box::new(layout::LayoutScene::load(
                self.layout_context(),
                layout::Windows::One(window),
                *set,
                *ui_scale,
            )?)),
            Subject::HudSet {
                set,
                ui_scale,
                all_windows,
            } => Scene::Layout(Box::new(layout::LayoutScene::load(
                self.layout_context(),
                layout::Windows::Hud { all: *all_windows },
                *set,
                *ui_scale,
            )?)),
            Subject::FrontScreen {
                screen,
                set,
                ui_scale,
            } => Scene::Layout(Box::new(layout::LayoutScene::load(
                self.layout_context(),
                layout::Windows::Screen(screen),
                *set,
                *ui_scale,
            )?)),
            Subject::Zone { .. } => return Err(ViewportError::Load("a zone loads apart".to_owned())),
        };
        if pending.frame_camera {
            match &scene {
                Scene::Object(scene) => self.camera.frame_bounds(scene.object.preview.bounds()),
                Scene::Effect(effect) => self.camera.frame_bounds(effect.bounds),
                _ => {}
            }
        }
        Ok(scene)
    }

    fn layout_context(&self) -> layout::Context<'_> {
        layout::Context {
            gpu: self.gpu,
            options: self.options,
            settings: self.settings,
            resolver: &self.assets.resolver,
            profile: &self.assets.profile.profile,
            size: self.resolution,
            progress: self.progress,
        }
    }

    fn load_look(&mut self, look: &Look) -> Result<Object, ViewportError> {
        let id = &look.character;
        self.report(id);
        let kind = self.kind_of(id)?;
        if kind != AssetKind::Character {
            return Err(ViewportError::Load(format!("{id} is a {kind}, not a character")));
        }
        for part in look.parts.iter().filter_map(|(_, part)| part.as_ref()) {
            self.kind_of(part)?;
        }
        let Preview::Character(mut character) =
            Preview::load(self.assets, id, AssetKind::Character).map_err(load_error)?
        else {
            return Err(ViewportError::Load(format!("{id} did not load as a character")));
        };
        let progress = self.progress;
        let report = |asset: &AssetId| {
            if let Some(progress) = progress {
                progress.report(LoadStep::Subject { asset: asset.clone() });
            }
        };
        self.assets
            .with_texture_group(Some(TextureGroup::Characters), |assets| {
                for (slot, part) in &look.parts {
                    if let Some(part) = part {
                        report(part);
                    }
                    character.apply(
                        assets,
                        CharacterAction::Part {
                            slot: slot.clone(),
                            id: part.clone(),
                        },
                    )?;
                }
                // The plugs and the clip are the character's own.
                report(id);
                for (slot, enabled) in &look.plugs {
                    character.apply(
                        assets,
                        CharacterAction::Plug {
                            slot: slot.clone(),
                            enabled: *enabled,
                        },
                    )?;
                }
                if let Some(clip) = &look.clip {
                    let index = match clip {
                        Clip::Index(index) => {
                            Some(*index).filter(|&index| character.clips().get(index).is_some())
                        }
                        Clip::Name(name) => character.clips().index_of(name),
                    }
                    .ok_or_else(|| format!("{id} has no clip {clip:?}"))?;
                    character.apply(assets, CharacterAction::Clip(index))?;
                }
                assets.textures.finish_pending(LOAD_TIMEOUT)?;
                character.check()
            })
            .map_err(load_error)?;
        Ok(Object::from(Preview::Character(character)))
    }

    /// Loads an effect subject and samples one loop of it for its bounds, here on the loader thread.
    fn load_effect(&mut self, id: &AssetId) -> Result<EffectSubject, ViewportError> {
        let kind = self.kind_of(id)?;
        if kind != AssetKind::Effect {
            return Err(ViewportError::Load(format!("{id} is a {kind}, not an effect")));
        }
        let capture = effect_capture(id)?;
        let mut settings =
            crate::capture::settings::Settings::from_values(self.settings.clone(), &BTreeMap::new(), false)
                .map_err(load_error)?;
        // The camera's distance follows the effect's size and the user's zoom, so its particles do not thin with it.
        settings.particle_thinning = false;
        let size = self.resolution;
        let camera = self.camera.effect_camera();
        let scene = EffectScene::new(&capture, self.assets, &mut [], false, &settings, size, camera)
            .map_err(load_error)?;
        EffectSubject::new(scene).map_err(load_error)
    }

    fn load_zone(
        &mut self,
        id: u32,
        view: &ZoneView,
        pending: &Pending,
        previous: Scene,
    ) -> Result<Scene, LoadFailure> {
        let Some(zones) = self.zones else {
            let reason = self
                .zones_error
                .map(str::to_owned)
                .unwrap_or_else(|| "the package has no zones table".to_owned());
            return Err((ViewportError::Missing(reason), previous));
        };
        let Some(asset) = zones.get(id).map(|row| zone_asset(&row)) else {
            return Err((ViewportError::Missing(format!("unknown zone ID {id}")), previous));
        };
        if let Some(asset) = &asset {
            self.report(asset);
        }
        let (mut current, kept) = match previous {
            Scene::World(state) => (Some(state.world), None),
            other => (None, Some(other)),
        };
        let restore = |current: Option<WorldScene>, kept: Option<Scene>| match (current, kept) {
            (Some(world), _) => Scene::World(Box::new(WorldState { world, fly: None })),
            (None, Some(scene)) => scene,
            (None, None) => Scene::None,
        };
        let preserve_camera = match view {
            ZoneView::Camera(camera) => {
                if pending.fresh {
                    *self.camera = camera.clone();
                }
                true
            }
            ZoneView::Default => !pending.frame_camera || !pending.fresh,
            ZoneView::FlyThrough { .. } => false,
        };
        let entered = WorldScene::enter(
            &mut current,
            zones,
            id,
            self.assets,
            self.camera,
            WorldEntry {
                options: self.options,
                size: self.resolution,
                preserve_camera,
                capture: None,
                objects: &[],
            },
        );
        if let Err(error) = entered {
            return Err((load_error(error), restore(current, kept)));
        }
        drop(kept);
        let Some(mut world) = current else {
            return Err((
                ViewportError::Load(format!("zone {id} did not load")),
                Scene::None,
            ));
        };
        let fly = match view {
            ZoneView::FlyThrough { frames } => {
                let frames = (*frames).max(1);
                let started = world
                    .choose_fly_through_weather()
                    .and_then(|()| crate::fly_through::camera_for_frame(&world, 0, frames));
                match started {
                    Ok(camera) => *self.camera = camera,
                    Err(error) => return Err((load_error(error), Scene::None)),
                }
                Some(FlyThrough { frame: 0, frames })
            }
            _ => None,
        };
        Ok(Scene::World(Box::new(WorldState { world, fly })))
    }
}

/// The zone asset a zones table row names; `None` when its name is not an asset ID (the zone's load then fails).
fn zone_asset(row: &cs_world::zone::ZoneRow<'_>) -> Option<AssetId> {
    row.zone.parse().ok()
}

/// The step a subject's load starts at: the first asset it reads ([`LoadStep::Subject`]), for a dressed character the
/// character its looks row names; `None` for a zone the zones table does not have, or a looks row the looks table
/// does not have, whose load fails at once.
fn subject_step(
    subject: &Subject,
    zones: Option<&Zones>,
    dressing: Option<&DressingTables>,
) -> Option<LoadStep> {
    let asset = match subject {
        Subject::Model(id) | Subject::Effect(id) => Some(id.clone()),
        Subject::Character(look) => Some(look.character.clone()),
        Subject::Dressed(dressed) => dressing
            .and_then(|tables| tables.looks().get(dressed.looks))
            .and_then(|row| row.character.parse().ok()),
        Subject::LayoutWindow { .. } | Subject::HudSet { .. } | Subject::FrontScreen { .. } => {
            layout::registry_id().ok()
        }
        Subject::Zone { id, .. } => zones
            .and_then(|zones| zones.get(*id))
            .and_then(|row| zone_asset(&row)),
    };
    asset.map(|asset| LoadStep::Subject { asset })
}

/// The box a camera frames when the subject has no bounds of its own, or an effect draws nothing in its loop.
fn default_bounds() -> Aabb {
    Aabb::new(Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 2.0, 1.0))
}

/// A one-object capture that starts the effect `id` at the origin at once, for the capture effect loader.
fn effect_capture(id: &AssetId) -> Result<Capture, ViewportError> {
    let mut object = toml::Table::new();
    object.insert("asset".to_owned(), toml::Value::String(id.to_string()));
    object.insert("trigger".to_owned(), toml::Value::Float(0.0));
    capture_of(vec![toml::Value::Table(object)])
}

/// A capture of `objects`: none for a scene that only draws a character's attached effects (ENG-165).
fn capture_of(objects: Vec<toml::Value>) -> Result<Capture, ViewportError> {
    let mut scene = toml::Table::new();
    scene.insert("objects".to_owned(), toml::Value::Array(objects));
    let mut root = toml::Table::new();
    root.insert("scene".to_owned(), toml::Value::Table(scene));
    toml::Value::Table(root)
        .try_into::<Capture>()
        .map_err(|error| ViewportError::Load(error.to_string()))
}

/// ENG-013: the viewer's own tick at F6, once per loop turn by the clamped frame step `dt`. An entered zone advances
/// its stages and effects here (ENG-011 steps 4 and 5); a previewed character advances its animation controllers and
/// pulse clock and simulates its cloak at the update LOD from this turn's camera (ANI-050). The draw only draws them.
pub(crate) fn tick_scene(
    assets: &Assets,
    camera: &mut Camera,
    world: Option<&mut WorldScene>,
    objects: &mut [Object],
    (size, debug): (PixelSize, DebugViews),
    dt: Duration,
) -> cs_engine::assets::Result<()> {
    if let Some(world) = world {
        return world.settle_frame(size, assets, camera, dt);
    }
    let view = View::preview(camera, size, dt, debug);
    for object in objects {
        if let Preview::Character(character) = &mut object.preview {
            character.update_preview(assets, &view, object.placement, dt)?;
        }
    }
    Ok(())
}

/// The viewer's draw of an entered zone (F9, ENG-012): it only prepares draw data from the state the tick left.
pub(crate) fn draw_world(
    world: &mut WorldScene,
    size: PixelSize,
    assets: &Assets,
    camera: &mut Camera,
) -> cs_engine::assets::Result<PreparedScene> {
    world.prepare_with(
        size,
        assets,
        camera,
        Duration::ZERO,
        WorldFrame {
            draw_only: true,
            ..WorldFrame::default()
        },
    )
}

/// The viewer's draw of a previewed asset (F9). A character's controllers, pulse clock and cloak are left to the tick
/// (ANI-050), also on a draw before the tick has first reached a newly loaded character; `view.elapsed` only drives
/// the texture animation clocks.
pub(crate) fn draw_preview(
    renderer: &mut SceneRenderer,
    size: PixelSize,
    assets: &Assets,
    objects: &mut [Object],
    view: &View,
    grid: i32,
) -> cs_engine::assets::Result<PreparedScene> {
    for object in &mut *objects {
        if let Preview::Character(character) = &mut object.preview {
            character.hold_preview();
        }
    }
    renderer.prepare(size, assets, objects, view, grid)
}
