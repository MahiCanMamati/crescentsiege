//! Main windowed viewer loop: routes input between `egui` and the camera, drives the [`Viewport`] that holds and
//! draws the previewed asset or zone, the stage and the `egui-wgpu` overlay, and handles `--smoke-test`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use cs_engine::assets::{LOAD_TIMEOUT, Result, RuntimeProfile};
use cs_engine::scene::camera::{Camera, CameraMode};
use cs_engine::scene::{CLEAR, Object, Placement, Preview, WorldScene};
use cs_pack_core::Limits;
use cs_platform::clock::{FrameTimer, monotonic_now};
use cs_platform::input::{
    ButtonState, CursorPosition, InputEvent, KeyCode, Modifiers, MouseButton, PhysicalKey,
};
use cs_platform::window::{App, PixelSize, PlatformEvent, WindowContext, WindowEvent};
use cs_render::{FrameResult, RenderOptions, RenderSettings, WindowRenderer};

use crate::browser::AssetCatalog;
use crate::controller;
use crate::package::OpenedPackage;
use crate::renderer::Overlay;
use crate::stage::{Stage, StageContext};
use crate::ui::{self, EguiBridge};
#[cfg(feature = "dev")]
use crate::viewport::ViewportState;
use crate::viewport::{Subject, Viewport, ViewportConfig, ViewportFrame, ZoneView};

const SMOKE_TEST_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_CAMERA_SAVE_NAME: &str = "viewer-camera.toml";
const ORBIT_RADIANS_PER_PIXEL: f32 = 0.006;
/// The viewer draws through its window's own scene pass, so the viewport's final pass never runs; any format does.
const UNUSED_TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Configuration passed into [`ViewerApp::new`].
#[derive(Debug)]
pub struct ViewerAppConfig {
    pub package: OpenedPackage,
    pub pack_limits: Limits,
    #[cfg(feature = "dev")]
    pub folder_reload: Option<crate::reload::FolderReload>,
    pub stats_file: Option<crate::stats::Csv>,
    pub developer: bool,
    pub camera: Camera,
    pub camera_path: Option<PathBuf>,
    pub smoke_test: Option<u64>,
    pub initial_zone: Option<u32>,
    pub max_step: Duration,
    pub render_settings: RenderSettings,
    pub profile: RuntimeProfile,
    pub grid_half_extent: i32,
    pub fly_speed: f32,
    pub stage: Stage,
    pub hide_ui: bool,
}

/// The windowed `cs-viewer` application.
#[derive(Debug)]
pub struct ViewerApp {
    package: OpenedPackage,
    pack_limits: Limits,
    #[cfg(feature = "dev")]
    folder_reload: Option<crate::reload::FolderReload>,
    catalog: AssetCatalog,
    /// The camera until the viewport exists, which holds it from then on.
    camera: Camera,
    camera_save_path: PathBuf,
    search_query: String,
    status_message: Option<String>,
    window: Option<WindowRenderer>,
    profile: Option<RuntimeProfile>,
    render_settings: RenderSettings,
    /// The previewed asset or entered zone, with the assets, zones table and camera behind it.
    viewport: Option<Viewport>,
    overlay: Option<Overlay>,
    initial_zone: Option<u32>,
    frame_pending: bool,
    preserve_camera: bool,
    egui: Option<EguiBridge>,
    smoke_test: Option<u64>,
    grid_half_extent: i32,
    fly_speed: f32,
    /// The stage for the previewed model; zone mode takes precedence over it.
    stage: Stage,
    /// The stage was on at the last sync, so the object stands on its ground.
    staged: bool,
    /// Frame the object on the stage at the next sync (a new selection).
    stage_reframe: bool,
    /// The side panels are hidden so the 3D view fills the window (`H`).
    hide_ui: bool,
    frame_timer: FrameTimer,
    last_dt_secs: f32,
    pending_dt: Duration,
    max_step: Duration,
    started_at: Duration,
    frames: u64,
    stats_file: Option<crate::stats::Csv>,
    developer: bool,
    stats_level: u8,
    stats_window: crate::stats::Window,
    stats_clock: Option<Duration>,
    stats_pending: Option<(Duration, cs_render::passes::FrameStats)>,

    error: Option<String>,
    held_keys: HashSet<KeyCode>,
    modifiers: Modifiers,
    left_drag: bool,
    middle_drag: bool,
    right_drag: bool,
    last_cursor: Option<CursorPosition>,
    ime_enabled: bool,
}

/// The one object as a slice, or an empty one.
fn object_slice(object: Option<&mut Object>) -> &mut [Object] {
    match object {
        Some(object) => std::slice::from_mut(object),
        None => &mut [],
    }
}

impl ViewerApp {
    /// Creates the viewer application shell for an opened content package.
    pub fn new(cfg: ViewerAppConfig) -> Self {
        let mut catalog = AssetCatalog::from_resolver(&cfg.package.resolver);
        if cfg.smoke_test.is_some()
            && cfg.initial_zone.is_none()
            && let Some(mesh_id) = catalog.select_first_mesh()
        {
            tracing::info!(asset = %mesh_id, "smoke test selected first mesh");
        }
        let preserve_camera = cfg.camera_path.is_some();
        let camera_save_path = cfg
            .camera_path
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CAMERA_SAVE_NAME));
        let now = monotonic_now();
        Self {
            package: cfg.package,
            pack_limits: cfg.pack_limits,
            #[cfg(feature = "dev")]
            folder_reload: cfg.folder_reload,
            catalog,
            camera: cfg.camera,
            camera_save_path,
            search_query: String::new(),
            status_message: None,
            window: None,
            profile: Some(cfg.profile),
            render_settings: cfg.render_settings,
            viewport: None,
            overlay: None,
            initial_zone: cfg.initial_zone,
            frame_pending: false,
            preserve_camera,
            egui: None,
            smoke_test: cfg.smoke_test,
            grid_half_extent: cfg.grid_half_extent,
            fly_speed: cfg.fly_speed,
            stage: cfg.stage,
            staged: false,
            stage_reframe: false,
            hide_ui: cfg.hide_ui,
            frame_timer: FrameTimer::with_max_step(cfg.max_step),
            last_dt_secs: 1.0 / 60.0,
            pending_dt: Duration::ZERO,
            max_step: cfg.max_step,
            started_at: now,
            frames: 0,
            stats_file: cfg.stats_file,
            developer: cfg.developer,
            stats_level: 0,
            stats_window: crate::stats::Window::default(),
            stats_clock: None,
            stats_pending: None,
            error: None,
            held_keys: HashSet::new(),
            modifiers: Modifiers::default(),
            left_drag: false,
            middle_drag: false,
            right_drag: false,
            last_cursor: None,
            ime_enabled: false,
        }
    }

    fn camera(&self) -> &Camera {
        self.viewport.as_ref().map_or(&self.camera, Viewport::camera)
    }

    fn camera_mut(&mut self) -> &mut Camera {
        match self.viewport.as_mut() {
            Some(viewport) => viewport.camera_mut(),
            None => &mut self.camera,
        }
    }

    fn in_zone(&self) -> bool {
        self.viewport.as_ref().and_then(Viewport::world).is_some()
    }

    /// Opens the viewport on the window's device, with the camera and debug views the viewer starts with. The program
    /// waits for the viewport's package to be prepared, as it always loaded it before its first frame.
    fn open_viewport(&mut self, gpu: &cs_render::GpuDevice, profile: RuntimeProfile) -> Result<Viewport> {
        let mut viewport = Viewport::new(
            gpu,
            ViewportConfig {
                package: self.package.clone(),
                limits: self.pack_limits,
                profile: Some(profile),
                profile_overrides: Vec::new(),
                render_settings: self.render_settings.clone(),
                target_format: UNUSED_TARGET_FORMAT,
                zones: None,
                sink: None,
            },
        )?;
        viewport.wait_prepared(LOAD_TIMEOUT)?;
        viewport.set_camera(self.camera.clone());
        viewport.set_grid_half_extent(self.grid_half_extent);
        viewport.debug_mut().grid = true;
        Ok(viewport)
    }

    #[cfg(feature = "dev")]
    fn reload_folder(&mut self) -> Result<()> {
        let Some(snapshot) = self
            .folder_reload
            .as_mut()
            .and_then(crate::reload::FolderReload::poll)
        else {
            return Ok(());
        };
        let (resolver, profile) = snapshot?;
        let viewport = self.viewport.as_mut().ok_or("viewer assets are unavailable")?;
        let mut catalog = AssetCatalog::from_resolver(&resolver);
        if let Some(id) = self.catalog.selected_id() {
            catalog.select(id.clone());
        }
        if catalog.selected().is_none() && viewport.object().is_some() {
            viewport.clear();
        }
        // The stage zone holds the old assets' resources; the next sync enters it again.
        self.stage.leave();
        self.stage_reframe = true;
        viewport.replace_package(std::sync::Arc::clone(&resolver), profile)?;
        // The program waits for the changed package, as it always applied it at once.
        viewport.wait_prepared(LOAD_TIMEOUT)?;
        self.status_message = match viewport.state() {
            ViewportState::Failed(error) => Some(error.to_string()),
            _ => None,
        };
        self.package.resolver = resolver;
        self.catalog = catalog;
        Ok(())
    }

    fn record_statistics(&mut self) -> Result<()> {
        let Some((start, render)) = self.stats_pending.take() else {
            return Ok(());
        };
        let now = monotonic_now();
        let clock = *self.stats_clock.get_or_insert(start);
        let begin = start.saturating_sub(clock);
        let end = now.saturating_sub(clock);
        let frame_ms = now.saturating_sub(start).as_secs_f64() * 1000.0;
        if self.stats_level != 0 {
            self.stats_window
                .push(end, crate::stats::Sample::windowed(frame_ms, render));
        }
        if let (Some(file), Some(viewport)) = (&mut self.stats_file, &self.viewport)
            && let Some(assets) = viewport.assets()
        {
            let world = viewport.world();
            let entities =
                usize::from(viewport.object().is_some_and(|object| {
                    world.is_none() && matches!(object.preview, Preview::Character(_))
                }));
            file.record(
                begin,
                end,
                crate::stats::Sample::windowed(frame_ms, render),
                || crate::stats::Gauges::read(assets, world, entities).windowed(),
            )?;
        }
        Ok(())
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    fn fail(&mut self, ctx: &mut WindowContext<'_>, message: String) {
        tracing::error!("{message}");
        if self.error.is_none() {
            self.error = Some(message);
        }
        ctx.exit();
    }

    fn frame_current_asset(&mut self) {
        let Some(viewport) = self.viewport.as_mut() else {
            self.camera.frame_bounds(cs_engine::scene::camera::Aabb::new(
                glam::Vec3::new(-1.0, 0.0, -1.0),
                glam::Vec3::new(1.0, 2.0, 1.0),
            ));
            self.status_message = Some("Framed bounds".to_owned());
            return;
        };
        if viewport.world().is_some() {
            self.status_message = viewport.frame_subject().err().map(|error| error.to_string());
            return;
        }
        if self.stage.world().is_some()
            && let Some(parts) = viewport.parts()
            && let Some(object) = parts.object
        {
            crate::stage::frame_object(parts.camera, object);
            self.status_message = Some("Framed bounds".to_owned());
            return;
        }
        self.status_message = viewport.frame_subject().err().map(|error| error.to_string());
        if self.status_message.is_none() {
            self.status_message = Some("Framed bounds".to_owned());
        }
    }

    fn load_selection(&mut self) -> bool {
        let Some(viewport) = self.viewport.as_mut() else {
            return true;
        };
        let Some(selected) = self.catalog.selected() else {
            viewport.clear();
            return true;
        };
        let subject = Subject::Model(selected.id.clone());
        if self.preserve_camera {
            viewport.set_subject_keep_camera(subject);
        } else {
            viewport.set_subject(subject);
        }
        match viewport.load_pending_with(false) {
            Ok(()) => {
                if !self.preserve_camera {
                    self.stage_reframe = true;
                }
                self.preserve_camera = false;
                self.status_message = None;
                true
            }
            Err(error) => {
                let message = format!("{}: {error}", selected.id);
                tracing::warn!("{message}");
                self.status_message = Some(message);
                false
            }
        }
    }

    fn load_zone(&mut self, id: u32, size: PixelSize) -> Result<()> {
        let viewport = self.viewport.as_mut().ok_or("viewer assets are unavailable")?;
        if viewport.zones().is_none() {
            return Err("release has no usable zones table".into());
        }
        viewport.set_resolution(size);
        if self.preserve_camera {
            let view = ZoneView::Camera(viewport.camera().clone());
            viewport.set_subject_keep_camera(Subject::Zone { id, view });
        } else {
            viewport.set_subject(Subject::Zone {
                id,
                view: ZoneView::Default,
            });
        }
        // A zone that does not load keeps what was shown before it.
        viewport
            .load_pending_with(true)
            .map_err(|error| format!("zone {id}: {error}"))?;
        self.catalog.clear_selection();
        self.stage.leave();
        self.staged = false;
        self.preserve_camera = false;
        self.status_message = None;
        Ok(())
    }

    /// Enters, moves or leaves the stage for the View panel's stage settings and places the previewed object on its
    /// ground. Zone mode keeps the stage idle. A stage that fails is turned off, with the error.
    fn sync_stage(&mut self, size: PixelSize, options: RenderOptions) -> std::result::Result<(), String> {
        let parts = match self.viewport.as_mut() {
            Some(viewport) if viewport.world().is_some() => return Ok(()),
            Some(viewport) => viewport.parts(),
            None => None,
        };
        let Some((assets, zones, camera, mut object)) =
            parts.and_then(|parts| Some((parts.assets, parts.zones?, parts.camera, parts.object)))
        else {
            if self.stage.enabled {
                self.stage.enabled = false;
                return Err("the stage needs the package's zones table".to_owned());
            }
            return Ok(());
        };
        if !self.stage.enabled {
            self.stage.leave();
            if std::mem::take(&mut self.staged)
                && let Some(object) = object
            {
                // Back on the plain preview: the object stands at the origin again.
                object.placement = Placement::default();
                camera.frame_bounds(object.preview.bounds());
            }
            return Ok(());
        }
        let reframe = std::mem::take(&mut self.stage_reframe) || !self.staged;
        let synced = self.stage.sync(
            StageContext {
                zones,
                assets,
                options,
                size,
            },
            camera,
            object.as_deref_mut(),
            reframe,
        );
        if let Err(error) = synced {
            self.stage.enabled = false;
            self.stage.leave();
            if let Some(object) = object {
                object.placement = Placement::default();
            }
            self.staged = false;
            return Err(format!("stage: {error}"));
        }
        self.staged = true;
        Ok(())
    }

    fn save_camera(&mut self) {
        match self.camera().save_file(&self.camera_save_path) {
            Ok(()) => {
                let msg = format!("Saved camera to {}", self.camera_save_path.display());
                tracing::info!(path = %self.camera_save_path.display(), "saved camera state");
                self.status_message = Some(msg);
            }
            Err(e) => {
                let msg = format!("Camera save failed: {e}");
                tracing::error!(error = %e, "failed to save camera state");
                self.status_message = Some(msg);
            }
        }
    }

    fn handle_camera_input(&mut self, input: &InputEvent) {
        let ui_wants_pointer = self.egui.as_ref().is_some_and(EguiBridge::wants_pointer);
        let ui_wants_keyboard = self.egui.as_ref().is_some_and(EguiBridge::wants_keyboard);

        match input {
            InputEvent::MouseButton {
                button,
                state,
                position,
                ..
            } => {
                let pressed = *state == ButtonState::Pressed;
                if pressed && ui_wants_pointer {
                    return;
                }
                self.last_cursor = Some(*position);
                match button {
                    MouseButton::Left => self.left_drag = pressed,
                    MouseButton::Middle => self.middle_drag = pressed,
                    MouseButton::Right => self.right_drag = pressed,
                    _ => {}
                }
            }
            InputEvent::CursorMoved(pos) => {
                if let Some(prev) = self.last_cursor {
                    let dx = (pos.x - prev.x) as f32;
                    let dy = (pos.y - prev.y) as f32;
                    if self.left_drag || self.right_drag {
                        self.camera_mut()
                            .rotate(-dx * ORBIT_RADIANS_PER_PIXEL, -dy * ORBIT_RADIANS_PER_PIXEL);
                    } else if self.middle_drag {
                        self.camera_mut().pan(dx, dy);
                    }
                }
                self.last_cursor = Some(*pos);
            }
            InputEvent::CursorLeft => {
                self.last_cursor = None;
            }
            InputEvent::Wheel(steps) if !ui_wants_pointer => match self.camera().mode {
                CameraMode::Orbit => self.camera_mut().zoom(steps.y),
                CameraMode::FreeFly => {
                    self.fly_speed = (self.fly_speed * 1.15_f32.powf(steps.y)).clamp(0.2, 500.0);
                }
            },
            InputEvent::Key(key) => {
                let PhysicalKey::Code(code) = key.physical else {
                    return;
                };
                if key.state == ButtonState::Released {
                    self.held_keys.remove(&code);
                    return;
                }
                if ui_wants_keyboard {
                    return;
                }
                self.held_keys.insert(code);
                if key.repeat {
                    return;
                }
                match code {
                    KeyCode::Tab if !self.in_zone() => {
                        self.camera_mut().toggle_mode();
                        tracing::debug!(mode = ?self.camera().mode, "toggled camera mode");
                    }
                    KeyCode::KeyF => self.frame_current_asset(),
                    KeyCode::KeyC => self.save_camera(),
                    KeyCode::KeyH => self.hide_ui = !self.hide_ui,
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl App for ViewerApp {
    fn started(&mut self, ctx: &mut WindowContext<'_>) {
        self.started_at = monotonic_now();
        self.frame_timer.reset();
        let Some(profile) = &self.profile else { return };
        match WindowRenderer::new(ctx, &self.render_settings, profile.render) {
            Ok(window) => self.window = Some(window),
            Err(error) => self.fail(ctx, error.to_string()),
        }
    }

    fn event(&mut self, ctx: &mut WindowContext<'_>, event: PlatformEvent) {
        if let Some(egui) = self.egui.as_mut() {
            egui.on_event(&event);
        }
        match &event {
            PlatformEvent::Window(WindowEvent::CloseRequested) => {
                tracing::info!("close requested");
                ctx.exit();
            }
            PlatformEvent::Window(WindowEvent::FocusChanged { focused: false }) => {
                self.held_keys.clear();
                self.modifiers = Modifiers::default();
                self.left_drag = false;
                self.middle_drag = false;
                self.right_drag = false;
            }
            PlatformEvent::Input(InputEvent::Modifiers(modifiers)) => self.modifiers = *modifiers,
            PlatformEvent::Input(input) => {
                if let InputEvent::Key(key) = input
                    && key.physical == PhysicalKey::Code(KeyCode::KeyF)
                    && key.state == ButtonState::Pressed
                    && !key.repeat
                    && self.modifiers.control
                    && self.modifiers.shift
                {
                    self.stats_level = (self.stats_level + 1) % if self.developer { 4 } else { 3 };
                } else {
                    self.handle_camera_input(input);
                }
            }
            _ => {}
        }
    }

    fn update(&mut self, ctx: &mut WindowContext<'_>) {
        let step = self.frame_timer.tick();
        self.pending_dt = self.pending_dt.saturating_add(step.dt).min(self.max_step);
        self.last_dt_secs = step.dt.as_secs_f32();
        let size = ctx.size();
        if let Some(viewport) = self.viewport.as_mut()
            && !size.is_empty()
        {
            let dt = step.dt.min(self.max_step);
            viewport.set_resolution(size);
            let zone = viewport.world().map(WorldScene::id);
            let tick = if zone.is_none() && self.stage.world().is_some() {
                match viewport.parts() {
                    Some(parts) => self
                        .stage
                        .tick(parts.assets, parts.camera, object_slice(parts.object), size, dt)
                        .map_err(|error| error.to_string()),
                    None => Ok(()),
                }
            } else {
                viewport.update(dt).map_err(|error| error.to_string())
            };
            if let Err(error) = tick {
                if let Some(id) = zone {
                    return self.fail(ctx, format!("zone {id}: {error}"));
                }
                if self.smoke_test.is_some() {
                    return self.fail(ctx, error);
                }
                if let Some(viewport) = self.viewport.as_mut() {
                    viewport.clear();
                }
                self.status_message = Some(format!("Preview failed: {error}"));
            }
        }

        // Sync OS IME state with whether egui currently has a text widget focused.
        let want_ime = self.egui.as_ref().is_some_and(EguiBridge::wants_keyboard);
        if want_ime != self.ime_enabled {
            self.ime_enabled = want_ime;
            ctx.set_text_input(want_ime);
        }

        if self.camera().mode == CameraMode::FreeFly && !want_ime {
            let forward = f32::from(self.held_keys.contains(&KeyCode::KeyW))
                - f32::from(self.held_keys.contains(&KeyCode::KeyS));
            let right = f32::from(self.held_keys.contains(&KeyCode::KeyD))
                - f32::from(self.held_keys.contains(&KeyCode::KeyA));
            let up = f32::from(
                self.held_keys.contains(&KeyCode::KeyE) || self.held_keys.contains(&KeyCode::Space),
            ) - f32::from(
                self.held_keys.contains(&KeyCode::KeyQ) || self.held_keys.contains(&KeyCode::ControlLeft),
            );
            let boost = if self.held_keys.contains(&KeyCode::ShiftLeft)
                || self.held_keys.contains(&KeyCode::ShiftRight)
            {
                3.0
            } else {
                1.0
            };
            let (speed, dt) = (self.fly_speed * boost, self.last_dt_secs);
            self.camera_mut().fly_move(forward, right, up, speed, dt);
        }

        if self.smoke_test.is_some() && monotonic_now().saturating_sub(self.started_at) > SMOKE_TEST_TIMEOUT {
            let msg = format!(
                "smoke test timed out after {}s with {} frames rendered",
                SMOKE_TEST_TIMEOUT.as_secs(),
                self.frames
            );
            self.fail(ctx, msg);
        }
    }

    fn render(&mut self, ctx: &mut WindowContext<'_>) {
        let Some(window) = self.window.as_mut() else {
            return;
        };
        match window.poll_frame() {
            Ok(Some(result)) => {
                self.frame_pending = false;
                if result == FrameResult::Presented {
                    self.frames += 1;
                    if let Err(error) = self.record_statistics() {
                        return self.fail(ctx, error.to_string());
                    }
                } else {
                    self.stats_pending = None;
                }
            }
            Ok(None) => {}
            Err(error) => return self.fail(ctx, error.to_string()),
        }
        if self.smoke_test.is_some_and(|target| self.frames >= target) {
            tracing::info!(frames = self.frames, "smoke test done; closing the window");
            ctx.exit();
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        if self.frame_pending || window.gpu().is_none() || !window.retry_delay().is_zero() {
            std::thread::sleep(window.retry_delay());
            return;
        }
        let Some(gpu) = window.gpu().cloned() else { return };
        let options = window.options();
        if let Some(profile) = self.profile.take() {
            let viewport = match self.open_viewport(&gpu, profile) {
                Ok(viewport) => viewport,
                Err(error) => return self.fail(ctx, error.to_string()),
            };
            if let Some(error) = viewport.zones_error().map(str::to_owned) {
                if self.initial_zone.is_some() {
                    return self.fail(ctx, error);
                }
                tracing::warn!(%error, "could not open zones table");
                self.status_message = Some(error);
            }
            self.viewport = Some(viewport);
            self.overlay = Some(Overlay::new(&gpu, options));
            self.egui = Some(EguiBridge::new(
                ctx.size(),
                ctx.scale_factor(),
                gpu.device().limits().max_texture_dimension_2d as usize,
            ));
            if self.initial_zone.is_none() && !self.load_selection() && self.smoke_test.is_some() {
                return self.fail(ctx, self.status_message.clone().unwrap_or_default());
            }
        }
        let size = ctx.size();
        if size.is_empty() || !ctx.is_rendering() {
            return;
        }
        if let Some(id) = self.initial_zone.take()
            && let Err(error) = self.load_zone(id, size)
        {
            return self.fail(ctx, error.to_string());
        }
        #[cfg(feature = "dev")]
        if let Err(error) = self.reload_folder() {
            tracing::warn!(%error, "could not reload developer package");
            self.status_message = Some(error.to_string());
        }
        if let Err(error) = self.sync_stage(size, options) {
            if self.smoke_test.is_some() {
                return self.fail(ctx, error);
            }
            tracing::warn!(%error, "stage failed");
            self.status_message = Some(error);
        }
        let (Some(viewport), Some(egui), Some(overlay)) =
            (&mut self.viewport, &mut self.egui, &mut self.overlay)
        else {
            return;
        };
        viewport.set_resolution(size);
        let frame_start = monotonic_now();
        let status = self.status_message.as_deref();
        let mut actions = ui::UiActions::default();
        let mut character_action = None;
        let mut world_control_error = None;
        let active_zone = viewport.world().map(WorldScene::id);
        let elapsed = monotonic_now().saturating_sub(self.started_at).as_secs_f64();
        // The program waited for the package when it opened the viewport, so its parts are there.
        let Some(parts) = viewport.parts() else {
            return;
        };
        let (zones, camera, debug) = (parts.zones, &*parts.camera, parts.debug);
        let (mut world, mut object, part_ids) = (parts.world, parts.object, &parts.assets.part_ids);
        let full_output = egui.run(elapsed, self.last_dt_secs, |ui| {
            if self.stats_level != 0 {
                self.stats_window.draw(ui, self.stats_level);
            }
            if self.hide_ui {
                return;
            }
            actions = ui::draw_viewer_ui(
                ui,
                &self.package.origin,
                ui::BrowserSelection {
                    catalog: &self.catalog,
                    zones,
                    active_zone,
                },
                &mut self.search_query,
                camera,
                status,
            );
            if let Some(world) = world.as_deref_mut() {
                world_control_error = controller::draw_world_controls(ui, world).err();
                return;
            }
            let character = object
                .as_deref_mut()
                .and_then(|object| match &mut object.preview {
                    Preview::Character(character) => Some(character.as_mut()),
                    Preview::Geometry(_) => None,
                });
            character_action = controller::draw_preview_controls(
                ui,
                debug,
                zones.map(|zones| (&mut self.stage, zones)),
                character,
                part_ids,
            );
        });
        if let Some(error) = world_control_error {
            self.status_message = Some(error.to_string());
        }
        if let Some(action) = character_action
            && let Some(parts) = viewport.parts()
            && let Some(Object {
                preview: Preview::Character(character),
                ..
            }) = parts.object
        {
            self.status_message = character
                .apply(parts.assets, action)
                .err()
                .map(|error| error.to_string());
        }
        let overlay = overlay.prepare(&gpu, size, full_output, egui.context());
        // The time since the last draw, for the texture animation clocks; the tick advanced everything else.
        viewport.set_undrawn(std::mem::take(&mut self.pending_dt));
        let frame = if let Some(id) = viewport.world().map(WorldScene::id) {
            match viewport.prepare_frame() {
                Ok(frame) => frame,
                Err(error) => return self.fail(ctx, format!("zone {id}: {error}")),
            }
        } else if self.stage.world().is_some()
            && let Some(parts) = viewport.parts()
        {
            match self.stage.draw(
                parts.assets,
                parts.camera,
                object_slice(parts.object),
                size,
                parts.debug.grid,
            ) {
                Ok(prepared) => ViewportFrame::from_scene(prepared),
                Err(error) => return self.fail(ctx, format!("stage: {error}")),
            }
        } else {
            let previewing = viewport.object().is_some();
            match viewport.prepare_frame() {
                Ok(frame) => frame,
                Err(error) if previewing && self.smoke_test.is_none() => {
                    // The viewport dropped the preview; draw the empty scene instead.
                    self.status_message = Some(format!("Preview failed: {error}"));
                    match viewport.prepare_frame() {
                        Ok(frame) => frame,
                        Err(error) => return self.fail(ctx, error.to_string()),
                    }
                }
                Err(error) => return self.fail(ctx, error.to_string()),
            }
        };
        let Some(window) = self.window.as_mut() else {
            return;
        };
        let stats = frame.stats();
        match window.request_frame(ctx, CLEAR, move |pass, _| {
            frame.draw(pass);
            overlay.draw(pass);
        }) {
            Ok(requested) => {
                self.frame_pending = requested;
                if requested && (self.stats_level != 0 || self.stats_file.is_some()) {
                    self.stats_pending = Some((frame_start, stats));
                }
            }
            Err(error) => return self.fail(ctx, error.to_string()),
        }
        if let Some(asset_id) = actions.select_asset
            && self.catalog.select(asset_id)
        {
            self.load_selection();
        }
        if let Some(id) = actions.select_zone
            && let Err(error) = self.load_zone(id, size)
        {
            tracing::warn!(%error, "zone load failed");
            self.status_message = Some(error.to_string());
        }
        if actions.toggle_camera_mode && !self.in_zone() {
            self.camera_mut().toggle_mode();
        }
        if actions.frame_camera {
            self.frame_current_asset();
        }
        if actions.save_camera {
            self.save_camera();
        }
    }

    fn stopping(&mut self) {
        self.stage.leave();
        self.viewport = None;
        self.overlay = None;
        self.window = None;
        self.egui = None;
    }
}

#[cfg(test)]
#[cfg(feature = "gpu")]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use cs_engine::assets::Assets;
    use cs_engine::scene::character::CharacterAction;
    use cs_engine::scene::{DebugViews, SceneRenderer, View};
    use cs_pack_core::{AssetKind, Limits};
    use cs_platform::config::LoadOptions;
    use cs_render::GpuDevice;

    use super::*;
    use crate::viewport::{draw_preview, tick_scene};

    // ENG-013, ANI-050: the viewer's tick (F6) advances a previewed character's animation and simulates its cloak
    // once per frame; its draw (F9), given the frame's elapsed time, advances neither, also before the first tick.
    #[test]
    fn ani_050_the_viewer_tick_simulates_the_cloak_and_its_draw_does_not() {
        const DT: Duration = Duration::from_millis(50);
        let size = PixelSize::new(128, 96);
        let folder = tempfile::tempdir().unwrap();
        cs_testdata::generate(folder.path()).unwrap();
        let package = crate::package::open_folder(folder.path(), Limits::default()).unwrap();
        let config = crate::config::registry()
            .unwrap()
            .load_with_env(LoadOptions::default(), &BTreeMap::new(), &[])
            .unwrap();
        let settings = crate::config::ViewerSettings::from_config(&config)
            .unwrap()
            .render_settings();
        let profile = RuntimeProfile::load(&package.resolver, &[]).unwrap();
        let gpu = GpuDevice::headless().unwrap();
        let mut assets = Assets::new(gpu.clone(), Arc::clone(&package.resolver), profile, &settings).unwrap();
        let mut renderer = SceneRenderer::new(&gpu, settings.render_options(assets.profile.render)).unwrap();
        let id = "characters/hero/hero.cschr".parse().unwrap();
        let preview = Preview::load(&mut assets, &id, AssetKind::Character).unwrap();
        let mut camera = Camera::default();
        camera.frame_bounds(preview.bounds());
        let mut objects = vec![Object::from(preview)];
        let state = |objects: &[Object]| match &objects[0].preview {
            Preview::Character(character) => (character.cloak_positions(), character.frame()),
            Preview::Geometry(_) => unreachable!("a character preview"),
        };
        let draw = |objects: &mut [Object], renderer: &mut SceneRenderer, camera: &Camera| {
            let view = View::preview(camera, size, DT, DebugViews::default());
            drop(draw_preview(renderer, size, &assets, objects, &view, 0).unwrap());
        };
        let initial = state(&objects);
        assert!(!initial.0.is_empty(), "the fixture character wears a cloak");
        draw(&mut objects, &mut renderer, &camera);
        assert_eq!(
            state(&objects),
            initial,
            "a draw before the first tick advanced the character"
        );
        for frame in 1..=3 {
            let before = state(&objects);
            tick_scene(
                &assets,
                &mut camera,
                None,
                &mut objects,
                (size, DebugViews::default()),
                DT,
            )
            .unwrap();
            let ticked = state(&objects);
            assert_ne!(
                ticked.0[0], before.0[0],
                "frame {frame}: the tick did not simulate the cloak"
            );
            assert_ne!(
                ticked.1, before.1,
                "frame {frame}: the tick did not advance the animation"
            );
            draw(&mut objects, &mut renderer, &camera);
            assert_eq!(
                state(&objects),
                ticked,
                "frame {frame}: the draw advanced the character"
            );
        }
    }

    // Issue #82: a previewed character's drawn pose follows its playback. A playing clip's pose changes as the tick
    // advances it; Pause holds it; a scrub to another frame and a switch to another clip change it.
    #[test]
    fn viewer_character_pose_follows_play_pause_scrub_and_clip() {
        const DT: Duration = Duration::from_millis(37);
        let size = PixelSize::new(96, 128);
        let folder = tempfile::tempdir().unwrap();
        cs_testdata::generate(folder.path()).unwrap();
        let package = crate::package::open_folder(folder.path(), Limits::default()).unwrap();
        let config = crate::config::registry()
            .unwrap()
            .load_with_env(LoadOptions::default(), &BTreeMap::new(), &[])
            .unwrap();
        let settings = crate::config::ViewerSettings::from_config(&config)
            .unwrap()
            .render_settings();
        let profile = RuntimeProfile::load(&package.resolver, &[]).unwrap();
        let gpu = GpuDevice::headless().unwrap();
        let mut assets = Assets::new(gpu.clone(), Arc::clone(&package.resolver), profile, &settings).unwrap();
        let mut renderer = crate::headless::HeadlessRenderer::new(&gpu, &assets, &settings, size).unwrap();
        let id = "characters/hero/hero.cschr".parse().unwrap();
        let preview = Preview::load(&mut assets, &id, AssetKind::Character).unwrap();
        let mut camera = Camera::default();
        camera.frame_bounds(preview.bounds());
        let mut objects = vec![Object::from(preview)];
        fn character(objects: &mut [Object]) -> &mut cs_engine::scene::character::Character {
            match &mut objects[0].preview {
                Preview::Character(character) => character,
                Preview::Geometry(_) => unreachable!("a character preview"),
            }
        }
        // Only the skinned pose moves the picture: no cloak simulation.
        character(&mut objects).cloaks = false;
        character(&mut objects).hold_preview();
        let mut image = |assets: &Assets, objects: &mut [Object]| {
            let view = View::preview(&camera, size, Duration::ZERO, DebugViews::default());
            renderer.render(assets, objects, &view).unwrap().rgba
        };
        let ticks = |assets: &Assets, objects: &mut [Object], count: usize| {
            for _ in 0..count {
                let mut camera = camera.clone();
                tick_scene(
                    assets,
                    &mut camera,
                    None,
                    objects,
                    (size, DebugViews::default()),
                    DT,
                )
                .unwrap();
            }
        };

        assert!(character(&mut objects).playing(), "a new preview plays");
        let start = image(&assets, &mut objects);
        ticks(&assets, &mut objects, 8);
        let played = image(&assets, &mut objects);
        assert_ne!(start, played, "the playing clip's pose did not change");

        character(&mut objects)
            .apply(&mut assets, CharacterAction::PlayPause)
            .unwrap();
        assert!(!character(&mut objects).playing(), "Play/Pause did not pause");
        let frame = character(&mut objects).frame();
        let paused = image(&assets, &mut objects);
        ticks(&assets, &mut objects, 8);
        assert_eq!(character(&mut objects).frame(), frame, "a paused clip advanced");
        assert_eq!(image(&assets, &mut objects), paused, "a paused pose moved");

        let main = character(&mut objects).main();
        let clip = character(&mut objects).clips().get(main).cloned().unwrap();
        let scrub = |assets: &mut Assets, objects: &mut [Object], frame: f32| {
            character(objects)
                .apply(assets, CharacterAction::Scrub(frame))
                .unwrap();
            ticks(assets, objects, 1);
        };
        scrub(&mut assets, &mut objects, clip.start);
        let first = image(&assets, &mut objects);
        scrub(&mut assets, &mut objects, f32::midpoint(clip.start, clip.end));
        let middle = image(&assets, &mut objects);
        assert_ne!(first, middle, "a scrub to another frame kept the pose");

        let other = (0..character(&mut objects).clips().clips().len())
            .find(|&index| index != main)
            .unwrap();
        character(&mut objects)
            .apply(&mut assets, CharacterAction::PlayPause)
            .unwrap();
        character(&mut objects)
            .apply(&mut assets, CharacterAction::Clip(other))
            .unwrap();
        ticks(&assets, &mut objects, 8);
        assert_eq!(character(&mut objects).main(), other);
        assert_ne!(
            image(&assets, &mut objects),
            middle,
            "a clip switch kept the pose"
        );
    }

    // REN-061: every mesh and character of a folder package renders to PNGs without a window, one per mesh and one
    // per sampled clip frame of a character; a zone mode without the zone fails without rendering.
    #[test]
    fn ren_061_render_all_writes_a_png_per_mesh_and_per_character_clip_sample() {
        use cs_pack_core::Role;

        use crate::args::{Bench, CrowdMode, FlyThrough, Headless};

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("content");
        cs_testdata::generate(&folder).unwrap();
        let package = crate::package::open_folder(&folder, Limits::default()).unwrap();
        let config = crate::config::registry()
            .unwrap()
            .load_with_env(LoadOptions::default(), &BTreeMap::new(), &[])
            .unwrap();
        let mut settings = crate::config::ViewerSettings::from_config(&config)
            .unwrap()
            .render_settings();
        settings.resolution = PixelSize::new(48, 36);
        let profile = || RuntimeProfile::load(&package.resolver, &[]).unwrap();
        let out = root.path().join("shots");
        crate::headless::run(
            Headless::RenderAll { out_dir: out.clone() },
            None,
            Arc::clone(&package.resolver),
            profile(),
            settings.clone(),
        )
        .unwrap();
        let mut meshes = 0;
        let mut characters = 0;
        for asset in package.resolver.assets_for(Role::Both) {
            let entry = asset.entry();
            let png = match entry.kind {
                AssetKind::Mesh => {
                    meshes += 1;
                    out.join(format!("{}.png", entry.id))
                }
                AssetKind::Character => {
                    characters += 1;
                    out.join(format!("{}/clip-0000-start.png", entry.id))
                }
                _ => continue,
            };
            let (image, _) = cs_engine::capture::images::read_png(&png).unwrap();
            assert_eq!((image.width, image.height), (48, 36), "{}", png.display());
            let (pixels, _) = image.rgba.as_chunks::<4>();
            assert!(
                pixels.iter().any(|pixel| *pixel != pixels[0]),
                "{} is flat",
                png.display()
            );
        }
        assert!(
            meshes > 0 && characters > 0,
            "{meshes} meshes, {characters} characters"
        );

        for mode in [
            Headless::FlyThrough {
                selection: FlyThrough::Zone(65_535),
                frames: 1,
            },
            Headless::Bench(Bench {
                zone: 65_535,
                size: PixelSize::new(48, 36),
                frames: Some(1),
                crowd: None,
                crowd_mode: CrowdMode::Representative,
            }),
        ] {
            let error = crate::headless::run(
                mode,
                None,
                Arc::clone(&package.resolver),
                profile(),
                settings.clone(),
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("zone"), "{error}");
        }
    }
}
