//! The window: opens it through the platform layer, renders the UI with the engine renderer, and
//! runs the host's [`ToolApp`] once per frame.

use std::{num::NonZeroU32, time::Duration};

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
    /// The host's folder and file picker, if any.
    pub picker: Option<Box<dyn Picker>>,
    /// The most frames drawn per second.
    pub max_fps: u32,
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
            .finish_non_exhaustive()
    }
}

impl ShellConfig {
    /// A window of 1280 by 800 with the neutral theme and no picker.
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
    } = config;
    let mut context = Context::new(theme)?;
    context.set_picker(picker);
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
        let input = self.sampler.sample(monotonic_now(), self.events.drain(..));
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
        self.context.viewports().render(&gpu, format);
        let Some(ui) = &mut self.ui_renderer else {
            return Ok(());
        };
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
