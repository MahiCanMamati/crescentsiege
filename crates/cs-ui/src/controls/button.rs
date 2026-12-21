//! Push and toggle buttons (UIS-030).

use cs_formats::layout::ButtonMode;

use crate::{NodeId, UiEvent, input::UiInput, tree::ButtonVisual};

use super::sound;

#[derive(Debug, Default)]
pub struct Button {
    checked: bool,
    pub(super) hovered: bool,
    /// Hover follows the cursor every frame instead of UIS-030's edge (a tree's row button, UIS-039).
    pub(super) level_hover: bool,
    pub(crate) held: Option<f64>,
    blink_time: f64,
}

impl Button {
    #[must_use]
    pub fn checked(&self) -> bool {
        self.checked
    }

    pub fn set_checked(&mut self, checked: bool) {
        self.checked = checked;
    }

    /// UIS-030 (Q-2088): a hide ends the hover and any press. The checked state stays; a blinking button keeps its
    /// blink phase.
    pub(super) fn reset_for_hide(&mut self, blinking: bool) {
        *self = Self {
            checked: self.checked,
            blink_time: if blinking { self.blink_time } else { 0.0 },
            ..Self::default()
        };
    }

    pub(super) fn tick(&mut self, dt: f64, period: f64) {
        self.blink_time = (self.blink_time + dt).rem_euclid(period * 2.0);
    }

    pub(super) fn role(&self, visual: ButtonVisual, period: f64) -> u32 {
        match visual {
            ButtonVisual::Disabled => 3,
            ButtonVisual::Blinking => {
                let cycle = 2.0 * period;
                u32::from(self.blink_time.rem_euclid(cycle) < period) + 1
            }
            ButtonVisual::Pressed => 1,
            _ if self.held.is_some() || self.checked => 1,
            ButtonVisual::Hover => 2,
            _ if self.hovered => 2,
            _ => 0,
        }
    }

    pub(super) fn mouse(&mut self, mouse: ButtonInput<'_>, events: &mut Vec<UiEvent>) -> bool {
        let ButtonInput {
            id,
            mode,
            over,
            leaves,
            input,
            dt,
            repeat_delay,
            sounds,
        } = mouse;
        if over && !self.hovered {
            sound(&sounds.hover, events);
        }
        if over {
            self.hovered = true;
        } else if leaves {
            self.hovered = false;
        }
        if let Some(held) = &mut self.held {
            if input.left.release {
                self.held = None;
                if mode == ButtonMode::Toggle {
                    self.checked = !self.checked;
                    events.push(UiEvent::Toggled {
                        node: id,
                        checked: self.checked,
                    });
                }
                events.push(UiEvent::Click { node: id });
                return true;
            }
            if input.left.held {
                *held += dt;
                if *held >= repeat_delay {
                    events.push(UiEvent::Repeat { node: id });
                }
                return true;
            }
            self.held = None;
        }
        if over && input.left.press {
            self.held = Some(0.0);
            sound(&sounds.click, events);
            events.push(UiEvent::Down { node: id });
            return true;
        }
        false
    }
}

pub(super) struct ButtonInput<'a> {
    pub id: NodeId,
    pub mode: ButtonMode,
    /// The cursor is over the button.
    pub over: bool,
    /// This pass ends the hover: the cursor crossed out of the rectangle since the previous frame (UIS-030).
    pub leaves: bool,
    pub input: &'a UiInput,
    pub dt: f64,
    pub repeat_delay: f64,
    pub sounds: &'a cs_formats::layout::NodeSounds,
}
