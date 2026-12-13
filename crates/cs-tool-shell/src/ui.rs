//! One frame of the shell: input, focus, the painter and host services.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use cs_formats::layout::Rect as LayoutRect;
use cs_platform::window::CursorShape;
use cs_ui::{
    UiPlatform,
    draw::UiDrawList,
    input::{ButtonState, KeyboardEvent, UiInput},
    text::{TextEngine, TextError},
};

use crate::{
    geom::Rect,
    paint::Painter,
    picker::{PickKind, PickRequest, Picker},
    theme::Theme,
    viewport::Viewports,
};

/// Identifies a widget that can take keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WidgetId(u64);

impl WidgetId {
    /// A new identity, unique in this process.
    #[must_use]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Focus and per-frame bookkeeping kept between frames.
#[derive(Debug, Default)]
struct UiState {
    focus: Option<WidgetId>,
    focus_claimed: bool,
    keys_taken: bool,
    wheel_taken: bool,
    cursor: CursorShape,
    text_input: Option<Rect>,
    text_input_was: Option<Rect>,
}

/// What the host should apply to the window after a frame.
#[derive(Debug)]
pub struct FrameOutput<R> {
    /// What the frame closure returned.
    pub value: R,
    /// The pointer shape the widgets asked for.
    pub cursor: CursorShape,
    /// Keyboard input no widget took, in stream order.
    pub unhandled_keys: Vec<KeyboardEvent>,
}

/// The shell's state between frames: theme, text engine, focus, viewports and the host picker.
pub struct Context {
    theme: Theme,
    text: TextEngine,
    state: UiState,
    viewports: Viewports,
    picker: Option<Box<dyn Picker>>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("theme", &self.theme)
            .field("viewports", &self.viewports)
            .field("picker", &self.picker.is_some())
            .finish_non_exhaustive()
    }
}

impl Context {
    /// A context drawing with `theme` and the built-in font.
    pub fn new(theme: Theme) -> Result<Self, TextError> {
        Ok(Self::with_text_engine(theme, Theme::text_engine()?))
    }

    /// A context drawing with `theme` and a text engine the host built.
    #[must_use]
    pub fn with_text_engine(theme: Theme, text: TextEngine) -> Self {
        Self {
            theme,
            text,
            state: UiState::default(),
            viewports: Viewports::default(),
            picker: None,
        }
    }

    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Supplies the host's folder and file picker; `None` removes it.
    pub fn set_picker(&mut self, picker: Option<Box<dyn Picker>>) {
        self.picker = picker;
    }

    /// The viewport panes, for adding panes and for the GPU pass.
    pub fn viewports(&mut self) -> &mut Viewports {
        &mut self.viewports
    }

    /// Runs one frame. `size` is the window's size in physical pixels and `scale` the UI scale.
    /// Commands go to `list`; `platform` gives the clipboard and the input method.
    pub fn frame<R>(
        &mut self,
        list: &mut UiDrawList,
        input: &UiInput,
        size: [f32; 2],
        scale: f32,
        platform: &mut dyn UiPlatform,
        run: impl FnOnce(&mut Ui<'_>) -> R,
    ) -> FrameOutput<R> {
        let Self {
            theme,
            text,
            state,
            viewports,
            picker,
        } = self;
        state.focus_claimed = false;
        state.keys_taken = false;
        state.wheel_taken = false;
        state.cursor = CursorShape::Default;
        state.text_input = None;
        viewports.begin_frame();
        let [width, height] = size;
        let bounds = Rect::from_size(width, height);
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let painter = Painter::new(text.begin_frame(list), theme.font.clone(), scale, bounds);
        let mut ui = Ui {
            input,
            painter,
            theme,
            scale,
            bounds,
            state,
            viewports,
            picker: picker.as_deref_mut(),
            platform,
        };
        let value = run(&mut ui);
        let Ui { state, platform, .. } = ui;
        if input.left.press && !state.focus_claimed {
            state.focus = None;
        }
        if state.text_input != state.text_input_was {
            platform.set_ime_allowed(state.text_input.is_some());
            if let Some(area) = state.text_input {
                platform.set_ime_cursor_area(layout_rect(area));
            }
            state.text_input_was = state.text_input;
        }
        let unhandled_keys = if state.keys_taken {
            Vec::new()
        } else {
            input.keyboard.clone()
        };
        FrameOutput {
            value,
            cursor: state.cursor,
            unhandled_keys,
        }
    }
}

fn layout_rect(rect: Rect) -> LayoutRect {
    [
        rect.x.floor() as i32,
        rect.y.floor() as i32,
        rect.right().ceil() as i32,
        rect.bottom().ceil() as i32,
    ]
}

/// One frame's access to input, drawing and services. Widgets take it in their `show` methods.
pub struct Ui<'a> {
    input: &'a UiInput,
    painter: Painter<'a>,
    theme: &'a Theme,
    scale: f32,
    bounds: Rect,
    state: &'a mut UiState,
    pub(crate) viewports: &'a mut Viewports,
    picker: Option<&'a mut (dyn Picker + 'static)>,
    platform: &'a mut dyn UiPlatform,
}

impl std::fmt::Debug for Ui<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ui")
            .field("bounds", &self.bounds)
            .field("scale", &self.scale)
            .finish_non_exhaustive()
    }
}

impl<'a> Ui<'a> {
    /// The whole window.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    #[must_use]
    pub fn theme(&self) -> &Theme {
        self.theme
    }

    /// The UI scale.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// A theme size in logical pixels, in physical pixels.
    #[must_use]
    pub fn px(&self, logical: f32) -> f32 {
        (logical * self.scale).round()
    }

    /// This frame's sampled input.
    #[must_use]
    pub fn input(&self) -> &UiInput {
        self.input
    }

    pub fn painter(&mut self) -> &mut Painter<'a> {
        &mut self.painter
    }

    /// The pointer position in physical pixels.
    #[must_use]
    pub fn pointer(&self) -> Option<[f32; 2]> {
        self.input.cursor.map(|cursor| [cursor.x as f32, cursor.y as f32])
    }

    /// Whether the pointer is over `rect` and inside the current clip.
    #[must_use]
    pub fn hovered(&self, rect: Rect) -> bool {
        self.pointer()
            .is_some_and(|point| rect.intersect(self.painter.clip()).contains(point))
    }

    /// Whether the left button went down over `rect` this frame.
    #[must_use]
    pub fn pressed(&self, rect: Rect) -> bool {
        self.input.left.press && self.hovered(rect)
    }

    /// Whether the left button went down twice quickly over `rect`.
    #[must_use]
    pub fn double_clicked(&self, rect: Rect) -> bool {
        self.input.left.double && self.hovered(rect)
    }

    /// Takes this frame's wheel movement if the pointer is over `rect` and no widget took it yet.
    pub fn take_wheel(&mut self, rect: Rect) -> [f32; 2] {
        if self.state.wheel_taken || self.input.wheel == [0.0; 2] || !self.hovered(rect) {
            return [0.0; 2];
        }
        self.state.wheel_taken = true;
        self.input.wheel
    }

    /// Asks for a pointer shape for this frame.
    pub fn set_cursor(&mut self, shape: CursorShape) {
        self.state.cursor = shape;
    }

    /// The focused widget.
    #[must_use]
    pub fn focused(&self) -> Option<WidgetId> {
        self.state.focus
    }

    /// Gives `id` the keyboard focus. Called on a click, this keeps the click from clearing it.
    pub fn focus(&mut self, id: WidgetId) {
        self.state.focus = Some(id);
        self.state.focus_claimed = true;
    }

    /// Takes the keyboard focus away from `id` if it has it.
    pub fn unfocus(&mut self, id: WidgetId) {
        if self.state.focus == Some(id) {
            self.state.focus = None;
        }
    }

    /// Takes this frame's keyboard events for the focused widget `id`. Empty for other widgets.
    pub fn take_keys(&mut self, id: WidgetId) -> Vec<KeyboardEvent> {
        if self.state.focus != Some(id) || self.state.keys_taken {
            return Vec::new();
        }
        self.state.keys_taken = true;
        self.input.keyboard.clone()
    }

    /// Key presses (and repeats) of this frame no widget took, for host shortcuts.
    #[must_use]
    pub fn free_key_presses(&self) -> Vec<&cs_ui::input::KeyEvent> {
        if self.state.keys_taken {
            return Vec::new();
        }
        self.input
            .keyboard
            .iter()
            .filter_map(|event| match event {
                KeyboardEvent::Key(key) if key.state == ButtonState::Pressed => Some(key),
                _ => None,
            })
            .collect()
    }

    /// Turns on the input method for this frame, with its candidate window near `caret`.
    pub fn text_input(&mut self, caret: Rect) {
        self.state.text_input = Some(caret);
    }

    pub fn clipboard_text(&mut self) -> Option<String> {
        self.platform.clipboard_text()
    }

    pub fn set_clipboard_text(&mut self, text: &str) {
        self.platform.set_clipboard_text(text);
    }

    /// The viewport panes: add panes here, then show them with [`Ui::viewport`].
    pub fn viewports(&mut self) -> &mut Viewports {
        self.viewports
    }

    /// Whether the host supplied a picker.
    #[must_use]
    pub fn has_picker(&self) -> bool {
        self.picker.is_some()
    }

    /// Asks the host's picker for a folder or a file. `None` without a picker or when cancelled.
    pub fn pick(&mut self, kind: PickKind, request: &PickRequest) -> Option<PathBuf> {
        let picker = self.picker.as_deref_mut()?;
        match kind {
            PickKind::Folder => picker.pick_folder(request),
            PickKind::File => picker.pick_file(request),
        }
    }
}

/// Host services for frames run without a window: an in-memory clipboard, no input method.
#[derive(Debug, Default)]
pub struct HeadlessPlatform {
    pub clipboard: Option<String>,
    /// Whether the shell last asked for text input.
    pub ime_allowed: bool,
}

impl UiPlatform for HeadlessPlatform {
    fn set_ime_allowed(&mut self, allowed: bool) {
        self.ime_allowed = allowed;
    }

    fn set_ime_purpose(&mut self, _purpose: cs_ui::ImePurpose) {}

    fn set_ime_cursor_area(&mut self, _rect: LayoutRect) {}

    fn clipboard_text(&mut self) -> Option<String> {
        self.clipboard.clone()
    }

    fn set_clipboard_text(&mut self, text: &str) {
        self.clipboard = Some(text.to_owned());
    }

    fn set_cursor_shape(&mut self, _shape: cs_ui::CursorShape) {}
}
