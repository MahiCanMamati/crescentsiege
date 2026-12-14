//! The window: opens it through the platform layer, renders the UI with the engine renderer, and
//! runs the host's [`ToolApp`] once per frame.
//!
//! The shell keeps a frame timer (ENG-162, Q-1831): each frame's time is split into
//! [`FrameTimes`], and a frame longer than the host's threshold ([`ShellConfig::frame_threshold`],
//! [`Ui::set_frame_threshold`], 100 ms unless set) is logged as a warning with that split. The
//! host and tests read the last frame's split with [`Ui::last_frame_times`] or
//! [`Context::last_frame_times`].

use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};

use cs_formats::layout::Rect as LayoutRect;
use cs_platform::{
    clipboard::Clipboard,
    clock::{FrameRateCap, monotonic_now},
    input::InputEvent,
    window::{
        self, App, CursorMode, PixelRect, PixelSize, PlatformEvent, WindowConfig, WindowContext, WindowError,
        WindowEvent, WindowMode,
    },
};
use cs_render::{
    Brightness, FrameResult, ProfileSettings, RenderError, RenderSettings, WindowRenderer,
    settings::{DEFAULT_UPLOAD_BUDGET, Quality},
    ui::{UiError, UiRenderer},
};
use cs_ui::{ImePurpose, UiPlatform, draw::UiDrawList, input::InputSampler, text::TextError};

use crate::{
    picker::Picker,
    theme::Theme,
    ui::{Context, Ui},
};

/// Input events kept while no frame is drawn (a minimised window).
const MAX_QUEUED_EVENTS: usize = 4096;

/// The frame time over which the shell logs a frame unless the host sets another threshold.
pub const DEFAULT_FRAME_THRESHOLD: Duration = Duration::from_millis(100);

/// Where one frame's time went (ENG-162). The parts do not overlap; what is left of
/// [`Self::total`] is the shell's own bookkeeping between them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTimes {
    /// From the frame's start to its end.
    pub total: Duration,
    /// The shell's layout work around the host's callback: sampling input, then starting and
    /// ending the UI frame (focus, input method, text).
    pub layout: Duration,
    /// The host's callbacks: [`ToolApp::frame`], in which the host lays out its panes and shows
    /// its widgets.
    pub host: Duration,
    /// Drawing the viewport panes ([`crate::ViewportPane::render`], the engine viewport's update
    /// and draw included).
    pub viewports: Duration,
    /// Drawing the UI: preparing its draw list for the GPU and submitting the frame.
    pub drawing: Duration,
}

/// A part of a frame the timer counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePart {
    Layout,
    Host,
    Viewports,
    Drawing,
}

/// The shell's frame timer: times each frame by part and logs one longer than the threshold.
#[derive(Debug)]
pub(crate) struct FrameTimer {
    threshold: Duration,
    /// When the open frame started.
    started: Option<Instant>,
    /// Whether the open frame has run its UI frame.
    ran: bool,
    current: FrameTimes,
    last: Option<FrameTimes>,
    last_slow: Option<FrameTimes>,
    slow: u64,
}

impl Default for FrameTimer {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_FRAME_THRESHOLD,
            started: None,
            ran: false,
            current: FrameTimes::default(),
            last: None,
            last_slow: None,
            slow: 0,
        }
    }
}

impl FrameTimer {
    pub(crate) fn threshold(&self) -> Duration {
        self.threshold
    }

    pub(crate) fn set_threshold(&mut self, threshold: Duration) {
        self.threshold = threshold;
    }

    /// Starts a frame, ending one still open.
    pub(crate) fn begin(&mut self) {
        self.end();
        self.started = Some(Instant::now());
        self.ran = false;
        self.current = FrameTimes::default();
    }

    /// Called as a UI frame starts: starts a frame unless one is open that has not run its UI
    /// frame yet (the shell started it before sampling input).
    pub(crate) fn ui_frame(&mut self) {
        if self.started.is_none() || self.ran {
            self.begin();
        }
        self.ran = true;
    }

    /// Counts `time` to `part` of the open frame.
    pub(crate) fn add(&mut self, part: FramePart, time: Duration) {
        let total = match part {
            FramePart::Layout => &mut self.current.layout,
            FramePart::Host => &mut self.current.host,
            FramePart::Viewports => &mut self.current.viewports,
            FramePart::Drawing => &mut self.current.drawing,
        };
        *total = total.saturating_add(time);
    }

    /// Ends the open frame, if any: records its times and logs it when it took longer than the
    /// threshold.
    pub(crate) fn end(&mut self) -> Option<FrameTimes> {
        let started = self.started.take()?;
        let mut times = std::mem::take(&mut self.current);
        times.total = started.elapsed();
        self.last = Some(times);
        if times.total > self.threshold {
            self.slow += 1;
            self.last_slow = Some(times);
            let ms = |time: Duration| time.as_secs_f64() * 1000.0;
            tracing::warn!(
                total_ms = ms(times.total),
                layout_ms = ms(times.layout),
                host_ms = ms(times.host),
                viewports_ms = ms(times.viewports),
                drawing_ms = ms(times.drawing),
                threshold_ms = ms(self.threshold),
                "slow tool shell frame"
            );
        }
        Some(times)
    }

    pub(crate) fn last(&self) -> Option<FrameTimes> {
        self.last
    }

    pub(crate) fn last_slow(&self) -> Option<FrameTimes> {
        self.last_slow
    }

    pub(crate) fn slow(&self) -> u64 {
        self.slow
    }
}

/// A tool built on the shell.
pub trait ToolApp {
    /// Called once per frame: lay out panes, show widgets and viewports, react to their responses.
    /// Add viewport panes through [`Ui::viewports`] on the first frame.
    fn frame(&mut self, ui: &mut Ui<'_>);

    /// The user asked to close the window. Return false to keep it open.
    fn close_requested(&mut self) -> bool {
        true
    }
}

/// How the shell's window opens.
pub struct ShellConfig {
    pub title: String,
    /// The initial client size in physical pixels.
    pub size: [u32; 2],
    /// The Wayland app ID and X11 class, for window-manager rules.
    pub app_id: Option<String>,
    pub theme: Theme,
    /// The UI scale; `None` follows the display's scale factor.
    pub ui_scale: Option<f64>,
    /// The host's folder and file picker, if any. The shell asks it on a thread of its own.
    pub picker: Option<Box<dyn Picker + Send>>,
    /// The most frames drawn per second.
    pub max_fps: u32,
    /// The frame time over which the shell logs a frame with where its time went
    /// ([`DEFAULT_FRAME_THRESHOLD`] unless set; the host may change it later with
    /// [`Ui::set_frame_threshold`]).
    pub frame_threshold: Duration,
}

impl std::fmt::Debug for ShellConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellConfig")
            .field("title", &self.title)
            .field("size", &self.size)
            .field("app_id", &self.app_id)
            .field("ui_scale", &self.ui_scale)
            .field("picker", &self.picker.is_some())
            .field("max_fps", &self.max_fps)
            .field("frame_threshold", &self.frame_threshold)
            .finish_non_exhaustive()
    }
}

impl ShellConfig {
    /// A window of 1280 by 800 with the neutral theme, no picker and the default frame threshold.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            size: [1280, 800],
            app_id: None,
            theme: Theme::neutral(),
            ui_scale: None,
            picker: None,
            max_fps: 60,
            frame_threshold: DEFAULT_FRAME_THRESHOLD,
        }
    }
}

/// Why the shell stopped.
#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error(transparent)]
    Window(#[from] WindowError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Ui(#[from] UiError),
    #[error("cannot load the shell font: {0}")]
    Text(#[from] TextError),
}

/// Opens the window and runs `app` until the window closes.
pub fn run(config: ShellConfig, app: &mut impl ToolApp) -> Result<(), ShellError> {
    let ShellConfig {
        title,
        size: [width, height],
        app_id,
        theme,
        ui_scale,
        picker,
        max_fps,
        frame_threshold,
    } = config;
    let mut context = Context::new(theme)?;
    context.set_picker(picker);
    context.set_frame_threshold(frame_threshold);
    let fps_cap = NonZeroU32::new(max_fps).map_or(FrameRateCap::Unlimited, FrameRateCap::Hz);
    let mode = WindowMode::Windowed {
        size: Some(PixelSize::new(width, height)),
    };
    let render_settings = RenderSettings {
        resolution: PixelSize::new(width, height),
        window_mode: mode.clone(),
        vsync: true,
        fps_cap,
        texture_quality: Quality::High,
        view_distance: 0,
        effect_detail: Quality::High,
        multisampling: None,
        brightness: Brightness::default(),
        upload_budget: DEFAULT_UPLOAD_BUDGET,
    };
    let mut window_config = WindowConfig::new(title);
    window_config.mode = mode;
    window_config.app_id = app_id;
    let mut shell = Shell {
        app,
        context,
        render_settings,
        ui_scale,
        sampler: InputSampler::new(Duration::from_millis(500), InputSampler::DEFAULT_DOUBLE_CLICK_PX),
        events: Vec::new(),
        clipboard: None,
        renderer: None,
        ui_renderer: None,
        pending: false,
        error: None,
    };
    window::run(window_config, &mut shell)?;
    match shell.error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

struct Shell<'a, A: ToolApp> {
    app: &'a mut A,
    context: Context,
    render_settings: RenderSettings,
    ui_scale: Option<f64>,
    sampler: InputSampler,
    events: Vec<InputEvent>,
    clipboard: Option<Clipboard>,
    renderer: Option<WindowRenderer>,
    ui_renderer: Option<UiRenderer>,
    pending: bool,
    error: Option<ShellError>,
}

impl<A: ToolApp> Shell<'_, A> {
    fn fail(&mut self, ctx: &mut WindowContext<'_>, error: ShellError) {
        tracing::error!("tool shell stopped: {error}");
        self.error = Some(error);
        ctx.exit();
    }

    fn draw(&mut self, ctx: &mut WindowContext<'_>) -> Result<(), ShellError> {
        let Some(renderer) = &mut self.renderer else {
            return Ok(());
        };
        if self.pending {
            return Ok(());
        }
        let Some(gpu) = renderer.gpu().cloned() else {
            return Ok(());
        };
        let options = renderer.options();
        if self.ui_renderer.is_none() {
            self.ui_renderer = Some(UiRenderer::new(&gpu, options)?);
        }
        let size = ctx.size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let scale = self
            .ui_scale
            .unwrap_or_else(|| ctx.scale_factor())
            .clamp(0.5, 4.0) as f32;
        self.context.timer().begin();
        let sampled = Instant::now();
        let input = self.sampler.sample(monotonic_now(), self.events.drain(..));
        self.context.timer().add(FramePart::Layout, sampled.elapsed());
        let mut list = UiDrawList::default();
        let app = &mut *self.app;
        let output = {
            let mut platform = Platform {
                ctx: &mut *ctx,
                clipboard: &mut self.clipboard,
            };
            self.context.frame(
                &mut list,
                &input,
                [size.width as f32, size.height as f32],
                scale,
                &mut platform,
                |ui| app.frame(ui),
            )
        };
        ctx.set_cursor(&CursorMode::Os(output.cursor));
        let format = options
            .color_pipeline
            .color_texture_format(wgpu::TextureFormat::Rgba8Unorm);
        let rendered = Instant::now();
        self.context.viewports().render(&gpu, format);
        self.context.timer().add(FramePart::Viewports, rendered.elapsed());
        let Some(ui) = &mut self.ui_renderer else {
            return Ok(());
        };
        let drawn = Instant::now();
        let viewports = self.context.viewports();
        let prepared = ui.prepare(size, &list, |id| viewports.texture_view(id))?;
        let [_, red, green, blue] = self.context.theme().colours.background.to_be_bytes();
        let clear = wgpu::Color {
            r: f64::from(red) / 255.0,
            g: f64::from(green) / 255.0,
            b: f64::from(blue) / 255.0,
            a: 1.0,
        };
        let Some(renderer) = &mut self.renderer else {
            return Ok(());
        };
        self.pending = renderer.request_frame_with_ui(ctx, clear, |_, _| {}, prepared)?;
        self.context.timer().add(FramePart::Drawing, drawn.elapsed());
        self.context.end_frame();
        std::thread::sleep(renderer.retry_delay());
        Ok(())
    }
}

impl<A: ToolApp> App for Shell<'_, A> {
    fn started(&mut self, ctx: &mut WindowContext<'_>) {
        match WindowRenderer::new(ctx, &self.render_settings, ProfileSettings::default()) {
            Ok(renderer) => self.renderer = Some(renderer),
            Err(error) => self.fail(ctx, error.into()),
        }
    }

    fn event(&mut self, ctx: &mut WindowContext<'_>, event: PlatformEvent) {
        match event {
            PlatformEvent::Window(WindowEvent::CloseRequested) => {
                if self.app.close_requested() {
                    ctx.exit();
                }
            }
            PlatformEvent::Input(input) => {
                // Input waits for the next drawn frame; bound it while nothing is drawn.
                if self.events.len() >= MAX_QUEUED_EVENTS {
                    self.events.drain(..MAX_QUEUED_EVENTS / 4);
                }
                self.events.push(input);
            }
            PlatformEvent::Window(_) => {}
        }
    }

    fn update(&mut self, ctx: &mut WindowContext<'_>) {
        if let Some(renderer) = &mut self.renderer {
            match renderer.poll_frame() {
                Ok(Some(FrameResult::Presented | FrameResult::Skipped)) => self.pending = false,
                Ok(None) => {}
                Err(error) => self.fail(ctx, error.into()),
            }
        }
    }

    fn render(&mut self, ctx: &mut WindowContext<'_>) {
        if let Err(error) = self.draw(ctx) {
            self.fail(ctx, error);
        }
    }

    fn stopping(&mut self) {
        self.ui_renderer = None;
        self.renderer = None;
    }
}

struct Platform<'a, 'w> {
    ctx: &'a mut WindowContext<'w>,
    clipboard: &'a mut Option<Clipboard>,
}

impl Platform<'_, '_> {
    fn clipboard(&mut self) -> Option<&mut Clipboard> {
        if self.clipboard.is_none() {
            *self.clipboard = Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }
}

impl UiPlatform for Platform<'_, '_> {
    fn window_focused(&self) -> bool {
        self.ctx.has_focus()
    }

    fn set_ime_allowed(&mut self, allowed: bool) {
        self.ctx.set_text_input(allowed);
    }

    fn set_ime_purpose(&mut self, purpose: ImePurpose) {
        self.ctx.set_ime_password(purpose == ImePurpose::Password);
    }

    fn set_ime_cursor_area(&mut self, [x, y, right, bottom]: LayoutRect) {
        self.ctx.set_ime_cursor_area(PixelRect {
            x,
            y,
            width: right.saturating_sub(x).max(1) as u32,
            height: bottom.saturating_sub(y).max(1) as u32,
        });
    }

    fn clipboard_text(&mut self) -> Option<String> {
        self.clipboard()?.paste_text().ok()
    }

    fn set_clipboard_text(&mut self, text: &str) {
        if let Some(clipboard) = self.clipboard() {
            let _ = clipboard.copy_text(text);
        }
    }

    // The shell sets the pointer shape itself from the frame's output.
    fn set_cursor_shape(&mut self, _shape: cs_ui::CursorShape) {}
}
