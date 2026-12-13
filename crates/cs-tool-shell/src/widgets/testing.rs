//! Headless frames for widget tests: the built-in theme and font, no window and no GPU.

use cs_ui::{
    draw::{UiDrawList, UiTexture},
    input::{
        ButtonState, CursorPosition, KeyEvent, KeyboardEvent, LogicalKey, Modifiers, MouseButtonState,
        NamedKey, PhysicalKey, TextEvent, UiInput,
    },
};

use cs_platform::input::KeyLocation;

use crate::{
    theme::Theme,
    ui::{Context, FrameOutput, HeadlessPlatform, Ui},
};

pub(crate) struct Harness {
    pub context: Context,
    pub platform: HeadlessPlatform,
    pub size: [f32; 2],
}

impl Harness {
    pub fn new() -> Self {
        Self {
            context: Context::new(Theme::neutral()).unwrap(),
            platform: HeadlessPlatform::default(),
            size: [800.0, 600.0],
        }
    }

    pub fn theme(&self) -> &Theme {
        self.context.theme()
    }

    pub fn frame<R>(&mut self, input: UiInput, run: impl FnOnce(&mut Ui<'_>) -> R) -> (R, UiDrawList) {
        let (output, list) = self.frame_output(input, run);
        (output.value, list)
    }

    pub fn frame_output<R>(
        &mut self,
        input: UiInput,
        run: impl FnOnce(&mut Ui<'_>) -> R,
    ) -> (FrameOutput<R>, UiDrawList) {
        let mut list = UiDrawList::default();
        let output = self
            .context
            .frame(&mut list, &input, self.size, 1.0, &mut self.platform, run);
        (output, list)
    }
}

pub(crate) fn move_to(x: f64, y: f64) -> UiInput {
    UiInput {
        cursor: Some(CursorPosition { x, y }),
        ..UiInput::default()
    }
}

pub(crate) fn press_at(x: f64, y: f64) -> UiInput {
    UiInput {
        left: MouseButtonState {
            press: true,
            held: true,
            ..MouseButtonState::default()
        },
        ..move_to(x, y)
    }
}

pub(crate) fn double_at(x: f64, y: f64) -> UiInput {
    let mut input = press_at(x, y);
    input.left.double = true;
    input
}

pub(crate) fn held_at(x: f64, y: f64) -> UiInput {
    UiInput {
        left: MouseButtonState {
            held: true,
            ..MouseButtonState::default()
        },
        ..move_to(x, y)
    }
}

pub(crate) fn release_at(x: f64, y: f64) -> UiInput {
    UiInput {
        left: MouseButtonState {
            release: true,
            ..MouseButtonState::default()
        },
        ..move_to(x, y)
    }
}

pub(crate) fn wheel_at(x: f64, y: f64, steps: f32) -> UiInput {
    UiInput {
        wheel: [0.0, steps],
        ..move_to(x, y)
    }
}

fn key_event(logical: LogicalKey) -> KeyboardEvent {
    KeyboardEvent::Key(KeyEvent {
        physical: PhysicalKey::Unidentified(None),
        logical,
        location: KeyLocation::Standard,
        state: ButtonState::Pressed,
        repeat: false,
        synthetic: false,
    })
}

pub(crate) fn named(key: NamedKey) -> KeyboardEvent {
    key_event(LogicalKey::Named(key))
}

pub(crate) fn character(text: &str) -> KeyboardEvent {
    key_event(LogicalKey::Character(text.to_owned()))
}

pub(crate) fn typed(text: &str) -> KeyboardEvent {
    KeyboardEvent::Text(TextEvent::Chars(text.to_owned()))
}

pub(crate) fn keys(events: Vec<KeyboardEvent>) -> UiInput {
    UiInput {
        keyboard: events,
        ..UiInput::default()
    }
}

pub(crate) fn control_keys(events: Vec<KeyboardEvent>) -> UiInput {
    UiInput {
        modifiers: Modifiers {
            control: true,
            ..Modifiers::default()
        },
        ..keys(events)
    }
}

/// Solid rectangles as (left, top, right, bottom) and colour.
pub(crate) fn fills(list: &UiDrawList) -> Vec<([f32; 4], u32)> {
    list.quads
        .iter()
        .filter(|quad| quad.texture == UiTexture::Solid)
        .map(|quad| (quad.rect, quad.colour))
        .collect()
}

pub(crate) fn solid_colours(list: &UiDrawList) -> Vec<u32> {
    fills(list).into_iter().map(|(_, colour)| colour).collect()
}

/// Glyph quads of the given colour.
pub(crate) fn glyphs(list: &UiDrawList, colour: u32) -> usize {
    list.quads
        .iter()
        .filter(|quad| matches!(quad.texture, UiTexture::GlyphAtlas(_)) && quad.colour == colour)
        .count()
}
