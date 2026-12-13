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

mod compose;
mod layout;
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
    DebugViews, Object, Preview, SceneRenderer, View, WorldEntry, WorldFrame, WorldScene, zones_for_release,
};
use cs_pack_core::{AssetId, AssetKind, Limits, Resolver};
use cs_platform::window::PixelSize;
use cs_render::passes::{FrameStats, PreparedScene};
use cs_render::settings::Quality;
use cs_render::ui::PreparedUi;
use cs_render::{GpuDevice, RenderOptions, RenderSettings};
use cs_world::effects::instance::EffectSerials;
use cs_world::zone::Zones;
use glam::Vec3;

use crate::capture::effects::EffectScene;
use crate::package::{OpenedPackage, PackageOrigin};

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
    /// Every HUD window the registry names (HUD-001), drawn together as [`Subject::LayoutWindow`] draws one.
    HudSet { set: Option<u32>, ui_scale: Option<f64> },
    /// A mesh, shape or character asset as authored.
    Model(AssetId),
    /// A character assembled from a look, posed by a clip; [`Viewport::set_heading`] turns it.
    Character(Look),
    /// A zone of the package's zones table, by its row ID.
    Zone { id: u32, view: ZoneView },
    /// An effect asset, started again each time it ends.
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
#[derive(Debug)]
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
    Object(Box<Object>),
    World(Box<WorldState>),
    Layout(Box<layout::LayoutScene>),
    Effect(Box<EffectScene>),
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
    resolver: Arc<Resolver>,
    profile: RuntimeProfile,
    carried: Carried,
    #[cfg(test)]
    hook: Option<LoadHook>,
}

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
            resolver,
            profile,
            carried,
            ..
        } = self;
        let loaded = Assets::new(gpu.clone(), resolver, profile, &settings)
            .map_err(load_error)
            .and_then(|mut assets| {
                carried.apply(&mut assets);
                let mut framed = camera.clone();
                let scene = Loader {
                    gpu: &gpu,
                    options,
                    settings: &settings,
                    resolution,
                    zones: zones.as_deref(),
                    zones_error: zones_error.as_deref(),
                    assets: &mut assets,
                    camera: &mut framed,
                }
                .load(&pending, Scene::None)
                .map_err(|(error, _)| error)?;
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

/// Draws one subject of an opened package (ENG-160). See the module documentation for the host contract.
pub struct Viewport {
    gpu: GpuDevice,
    options: RenderOptions,
    settings: RenderSettings,
    origin: PackageOrigin,
    limits: Limits,
    profile_overrides: Vec<String>,
    assets: Assets,
    renderer: SceneRenderer,
    zones: Option<Arc<Zones>>,
    zones_error: Option<String>,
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
}

impl std::fmt::Debug for Viewport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Viewport")
            .field("origin", &self.origin)
            .field("resolution", &self.resolution)
            .field("subject", &self.subject)
            .field("state", &self.state)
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
    pub fn new(gpu: &GpuDevice, config: ViewportConfig) -> Result<Self, ViewportError> {
        let resolver = Arc::clone(&config.package.resolver);
        let profile = match config.profile {
            Some(profile) => profile,
            None => RuntimeProfile::load(&resolver, &config.profile_overrides).map_err(load_error)?,
        };
        let options = config.render_settings.render_options(profile.render);
        let (zones, zones_error) = match zones_for_release(&resolver, &profile) {
            Ok(zones) => (zones, None),
            Err(error) => (None, Some(error.to_string())),
        };
        let assets =
            Assets::new(gpu.clone(), resolver, profile, &config.render_settings).map_err(load_error)?;
        let renderer = SceneRenderer::new(gpu, options).map_err(render_error)?;
        let compose = compose::Compose::new(gpu, options, config.target_format);
        Ok(Self {
            gpu: gpu.clone(),
            options,
            resolution: config.render_settings.resolution,
            settings: config.render_settings,
            origin: config.package.origin,
            limits: config.limits,
            profile_overrides: config.profile_overrides,
            assets,
            renderer,
            zones: zones.map(Arc::new),
            zones_error,
            camera: Camera::default(),
            debug: DebugViews::default(),
            grid: 20,
            subject: None,
            shown: None,
            pending: None,
            loading: None,
            latest: Arc::new(AtomicU64::new(0)),
            loader: None,
            state: ViewportState::Empty,
            scene: Scene::None,
            undrawn: Duration::ZERO,
            compose,
            #[cfg(test)]
            load_hook: None,
        })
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
        self.state = ViewportState::Empty;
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

    /// The subject shown or loading.
    pub fn subject(&self) -> Option<&Subject> {
        self.subject.as_ref()
    }

    /// Whether the subject is loading, ready or failed.
    pub fn state(&self) -> &ViewportState {
        &self.state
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
        if let Scene::Object(object) = &mut self.scene {
            object.placement.heading = radians;
        }
    }

    /// The bounds of a model or character subject, as authored at the origin.
    pub fn bounds(&self) -> Option<Aabb> {
        match &self.scene {
            Scene::Object(object) => Some(object.preview.bounds()),
            _ => None,
        }
    }

    /// Frames the camera on the subject: a zone's start camera, a model's bounds, or a default box.
    pub fn frame_subject(&mut self) -> Result<(), ViewportError> {
        match &self.scene {
            Scene::World(state) => state.world.reset_camera(&mut self.camera).map_err(load_error),
            Scene::Object(object) => {
                self.camera.frame_bounds(object.preview.bounds());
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

    /// The package's resolved view.
    pub fn resolver(&self) -> &Arc<Resolver> {
        &self.assets.resolver
    }

    /// The package's zones table; `None` when it has none or it did not open ([`Self::zones_error`]).
    pub fn zones(&self) -> Option<&Zones> {
        self.zones.as_deref()
    }

    /// Why the package's zones table did not open, when it did not.
    pub fn zones_error(&self) -> Option<&str> {
        self.zones_error.as_deref()
    }

    pub fn assets(&self) -> &Assets {
        &self.assets
    }

    /// The render options the viewport's scene and UI passes are made for.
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
            Scene::Object(object) => Some(object),
            _ => None,
        }
    }

    /// The engine state behind the viewport, borrowed together.
    pub fn parts(&mut self) -> ViewportParts<'_> {
        let (object, world) = match &mut self.scene {
            Scene::Object(object) => (Some(object.as_mut()), None),
            Scene::World(state) => (None, Some(&mut state.world)),
            _ => (None, None),
        };
        ViewportParts {
            assets: &mut self.assets,
            zones: self.zones.as_deref(),
            camera: &mut self.camera,
            debug: &mut self.debug,
            object,
            world,
        }
    }

    /// Loads a subject waiting from [`Self::set_subject`] (or loading on the loader thread) now, on the caller's
    /// thread, and returns the state it left. A host with a frame loop lets [`Self::update`] load it instead.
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
        let Some(pending) = self
            .pending
            .take()
            .or_else(|| self.loading.take().map(|loading| loading.pending))
        else {
            return Ok(());
        };
        self.supersede();
        let previous = std::mem::replace(&mut self.scene, Scene::None);
        match self.loader().load(&pending, previous) {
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

    /// Starts the load of a waiting subject, or applies a finished one, else advances the subject shown by `dt`: a
    /// character's animation, a zone's stages and effects and a fly-through's camera, an effect's loop (ENG-013's
    /// tick). A load is never waited for: while it runs on the loader thread, the subject shown before keeps
    /// advancing. The update
    /// that applies a load does not advance it; a failed load is returned and leaves the viewport
    /// [`ViewportState::Failed`]. A failed tick of a shown subject drops it and is returned, and leaves the viewport
    /// [`ViewportState::Failed`] unless a newer subject is waiting or loading.
    pub fn update(&mut self, dt: Duration) -> Result<(), ViewportError> {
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

    /// Starts the load of a waiting subject, then waits up to `timeout` for the load to finish and applies it, for a
    /// host without a frame loop (a test, a headless tool). Returns the state it left: still
    /// [`ViewportState::Loading`] when the time ran out.
    pub fn wait_ready(&mut self, timeout: Duration) -> &ViewportState {
        // A subject loaded here leaves its result in the state.
        let _ = self.start_load();
        let deadline = Instant::now() + timeout;
        while self.loading.is_some() && self.receive(Some(deadline)).is_some() {}
        &self.state
    }

    /// Hands a waiting subject to the loader thread, starting the thread with the first load. Returns the failure
    /// when the loader thread cannot take it.
    fn start_load(&mut self) -> Option<Result<(), ViewportError>> {
        let pending = self.pending.take()?;
        let generation = self.supersede();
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
            resolver: Arc::clone(&self.assets.resolver),
            profile: self.assets.profile.clone(),
            carried: Carried::of(&self.assets),
            #[cfg(test)]
            hook: self.load_hook.clone(),
        };
        let sent = self
            .loader
            .as_ref()
            .is_some_and(|loader| loader.jobs.send(job).is_ok());
        if sent {
            self.loading = Some(InFlight { generation, pending });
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
                let old_assets = std::mem::replace(&mut self.assets, assets);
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
        self.assets.prune();
        self.shown = None;
        self.state = ViewportState::Failed(error);
    }

    /// A shown subject that failed to tick or draw: it is dropped, and the viewport is failed unless a newer subject
    /// is waiting or loading.
    fn fail(&mut self, error: ViewportError) {
        self.scene = Scene::None;
        self.shown = None;
        if self.pending.is_none() && self.loading.is_none() {
            self.state = ViewportState::Failed(error);
        }
    }

    fn tick(&mut self, dt: Duration) -> Result<(), ViewportError> {
        let size = self.resolution;
        if size.is_empty() {
            return Ok(());
        }
        match &mut self.scene {
            Scene::None | Scene::Layout(_) => Ok(()),
            Scene::Object(object) => tick_scene(
                &self.assets,
                &mut self.camera,
                None,
                std::slice::from_mut(object.as_mut()),
                (size, self.debug),
                dt,
            )
            .map_err(load_error),
            Scene::World(state) => {
                if let Some(fly) = &mut state.fly {
                    fly.frame = (fly.frame + 1) % fly.frames;
                    self.camera = crate::fly_through::camera_for_frame(&state.world, fly.frame, fly.frames)
                        .map_err(load_error)?;
                }
                tick_scene(
                    &self.assets,
                    &mut self.camera,
                    Some(&mut state.world),
                    &mut [],
                    (size, self.debug),
                    dt,
                )
                .map_err(load_error)
            }
            Scene::Effect(scene) => {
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
    /// With no subject (or one loading or failed) only the debug grid, if on, is drawn. A failed draw of the subject
    /// leaves the viewport [`ViewportState::Failed`] and is returned; the next frame draws without it.
    pub fn prepare_frame(&mut self) -> Result<ViewportFrame, ViewportError> {
        let size = self.resolution;
        if size.is_empty() {
            return Err(ViewportError::Render(
                "the viewport resolution is empty".to_owned(),
            ));
        }
        let elapsed = std::mem::take(&mut self.undrawn);
        let prepared = match &mut self.scene {
            Scene::None => {
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                draw_preview(&mut self.renderer, size, &self.assets, &mut [], &view, self.grid)
                    .map(|scene| (Some(scene), None))
                    .map_err(render_error)
            }
            Scene::Object(object) => {
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                draw_preview(
                    &mut self.renderer,
                    size,
                    &self.assets,
                    std::slice::from_mut(object.as_mut()),
                    &view,
                    self.grid,
                )
                .map(|scene| (Some(scene), None))
                .map_err(render_error)
            }
            Scene::World(state) => draw_world(&mut state.world, size, &self.assets, &mut self.camera)
                .map(|scene| (Some(scene), None))
                .map_err(render_error),
            Scene::Layout(layout) => layout.prepare(size).map(|ui| (None, Some(ui))),
            Scene::Effect(scene) => {
                let view = View::preview(&self.camera, size, elapsed, self.debug);
                scene.effects.set_camera(self.camera.effect_camera());
                scene
                    .resize(&self.assets, self.options, size)
                    .and_then(|()| scene.prepare(&self.assets, &mut [], &view))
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

    /// ENG-161: the host changed the assets `changed` in the package folder. The folder is read again and, when any
    /// of them differs from what the viewport holds, the subject is loaded again from it as hot reload does
    /// (ENG-085): every cache starts over from the new package view and the camera stays. A package that does not
    /// read, or a subject that no longer loads while it was shown, keeps the old package and subject and returns the
    /// error; a subject that was not shown fails as any load does. A packed release cannot change and gives
    /// [`ViewportError::Unsupported`].
    pub fn reload(&mut self, changed: &[AssetId]) -> Result<(), ViewportError> {
        let PackageOrigin::Folder(folder) = &self.origin else {
            return Err(ViewportError::Unsupported(
                "only a folder package can be reloaded".to_owned(),
            ));
        };
        if changed.is_empty() {
            return Ok(());
        }
        let resolver = cs_pack::load_folder(folder, None, &self.limits, &crate::package::supported_formats())
            .map_err(|error| ViewportError::Reload(error.to_string()))?;
        let differs = changed.iter().any(|id| {
            let before = self.assets.resolver.get(id).map(|asset| asset.entry());
            let after = resolver.get(id).map(|asset| asset.entry());
            before != after
        });
        if !differs {
            return Ok(());
        }
        let profile = RuntimeProfile::load(&resolver, &self.profile_overrides)
            .map_err(|error| ViewportError::Reload(error.to_string()))?;
        self.replace_package(Arc::new(resolver), profile)
    }

    /// Replaces the package view and profile with a rebuilt one (a reloaded folder package), loading the subject
    /// again from it with the camera kept, as [`Self::reload`] does.
    pub fn replace_package(
        &mut self,
        resolver: Arc<Resolver>,
        profile: RuntimeProfile,
    ) -> Result<(), ViewportError> {
        let zones = zones_for_release(&resolver, &profile)
            .map_err(|error| ViewportError::Reload(error.to_string()))?;
        let assets = Assets::new(self.gpu.clone(), Arc::clone(&resolver), profile, &self.settings)
            .map_err(|error| ViewportError::Reload(error.to_string()))?;
        // A load running from the old package is discarded; its subject waits to load from the new one.
        if let Some(loading) = self.loading.take() {
            self.supersede();
            self.pending.get_or_insert(loading.pending);
        }
        let old_resolver = Arc::clone(&self.assets.resolver);
        let old_scene = std::mem::replace(&mut self.scene, Scene::None);
        let old_assets = std::mem::replace(&mut self.assets, assets);
        let old_zones = std::mem::replace(&mut self.zones, zones.map(Arc::new));
        let old_zones_error = self.zones_error.take();
        let reload = match (&self.pending, &self.subject) {
            (Some(_), _) | (None, None) => None,
            (None, Some(subject)) => Some(Pending {
                subject: subject.clone(),
                frame_camera: false,
                fresh: false,
            }),
        };
        let shown = !matches!(old_scene, Scene::None);
        if let Some(pending) = reload {
            match self.loader().load(&pending, Scene::None) {
                Ok(scene) => {
                    self.scene = scene;
                    self.state = ViewportState::Ready;
                }
                Err((error, _)) if shown => {
                    self.assets = old_assets;
                    self.zones = old_zones;
                    self.zones_error = old_zones_error;
                    self.scene = old_scene;
                    return Err(ViewportError::Reload(error.to_string()));
                }
                Err((error, _)) => {
                    self.shown = None;
                    self.state = ViewportState::Failed(error);
                }
            }
        }
        crate::reload::log_changes(&old_resolver, &resolver);
        drop(old_scene);
        drop(old_assets);
        Ok(())
    }

    /// The viewport's own caches, zones and camera, to load a subject into on the caller's thread.
    fn loader(&mut self) -> Loader<'_> {
        Loader {
            gpu: &self.gpu,
            options: self.options,
            settings: &self.settings,
            resolution: self.resolution,
            zones: self.zones.as_deref(),
            zones_error: self.zones_error.as_deref(),
            assets: &mut self.assets,
            camera: &mut self.camera,
        }
    }
}

/// What a subject loads with: the package's caches, its zones and the render settings, and the camera a load frames
/// or moves. The viewport's own on the caller's thread ([`Viewport::load_pending`], [`Viewport::reload`]); fresh
/// caches and a copy of the camera on the loader thread.
struct Loader<'a> {
    gpu: &'a GpuDevice,
    options: RenderOptions,
    settings: &'a RenderSettings,
    resolution: PixelSize,
    zones: Option<&'a Zones>,
    zones_error: Option<&'a str>,
    assets: &'a mut Assets,
    camera: &'a mut Camera,
}

impl Loader<'_> {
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
                let kind = self.kind_of(id)?;
                let preview = Preview::load(self.assets, id, kind).map_err(load_error)?;
                Scene::Object(Box::new(Object::from(preview)))
            }
            Subject::Character(look) => Scene::Object(Box::new(self.load_look(look)?)),
            Subject::Effect(id) => Scene::Effect(Box::new(self.load_effect(id)?)),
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
            Subject::HudSet { set, ui_scale } => Scene::Layout(Box::new(layout::LayoutScene::load(
                self.layout_context(),
                layout::Windows::Hud,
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
                Scene::Object(object) => self.camera.frame_bounds(object.preview.bounds()),
                Scene::Effect(_) => self.camera.frame_bounds(default_bounds()),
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
        }
    }

    fn load_look(&mut self, look: &Look) -> Result<Object, ViewportError> {
        let id = &look.character;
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
        self.assets
            .with_texture_group(Some(TextureGroup::Characters), |assets| {
                for (slot, part) in &look.parts {
                    character.apply(
                        assets,
                        CharacterAction::Part {
                            slot: slot.clone(),
                            id: part.clone(),
                        },
                    )?;
                }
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

    fn load_effect(&mut self, id: &AssetId) -> Result<EffectScene, ViewportError> {
        let kind = self.kind_of(id)?;
        if kind != AssetKind::Effect {
            return Err(ViewportError::Load(format!("{id} is a {kind}, not an effect")));
        }
        let capture = effect_capture(id)?;
        let settings =
            crate::capture::settings::Settings::from_values(self.settings.clone(), &BTreeMap::new(), false)
                .map_err(load_error)?;
        let size = self.resolution;
        let camera = self.camera.effect_camera();
        EffectScene::new(&capture, self.assets, &mut [], false, &settings, size, camera).map_err(load_error)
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
        if zones.get(id).is_none() {
            return Err((ViewportError::Missing(format!("unknown zone ID {id}")), previous));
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

/// The box a camera frames when the subject has no bounds of its own.
fn default_bounds() -> Aabb {
    Aabb::new(Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 2.0, 1.0))
}

/// A one-object capture that starts the effect `id` at the origin at once, for the capture effect loader.
fn effect_capture(id: &AssetId) -> Result<Capture, ViewportError> {
    let mut object = toml::Table::new();
    object.insert("asset".to_owned(), toml::Value::String(id.to_string()));
    object.insert("trigger".to_owned(), toml::Value::Float(0.0));
    let mut scene = toml::Table::new();
    scene.insert(
        "objects".to_owned(),
        toml::Value::Array(vec![toml::Value::Table(object)]),
    );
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
