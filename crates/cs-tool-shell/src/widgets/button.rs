//! A push button.

use crate::{geom::Rect, paint::Align, ui::Ui};

use super::Press;

/// A button with a text label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub enabled: bool,
    press: Press,
}

impl Button {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            enabled: true,
            press: Press::default(),
        }
    }

    /// Whether the button is held down.
    #[must_use]
    pub fn is_down(&self) -> bool {
        self.press.is_down()
    }

    /// Draws the button and returns whether it was clicked this frame.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> bool {
        let clicked = self.press.update(ui, rect, self.enabled);
        let hovered = ui.hovered(rect);
        let colours = ui.theme().colours;
        let padding = ui.px(ui.theme().metrics.padding);
        let (fill, text) = if !self.enabled {
            (colours.control, colours.text_disabled)
        } else if self.press.is_down() && hovered {
            (colours.control_pressed, colours.text)
        } else if hovered {
            (colours.control_hover, colours.text)
        } else {
            (colours.control, colours.text)
        };
        let border = ui.px(1.0);
        let painter = ui.painter();
        painter.fill(rect, fill);
        painter.outline(rect, border, colours.border);
        let inner = Rect::new(rect.x + padding, rect.y, rect.w - 2.0 * padding, rect.h);
        painter.text(inner, &self.label, text, Align::Centre);
        clicked
    }
}

#[cfg(test)]
mod tests {
    use super::Button;
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, held_at, move_to, press_at, release_at, solid_colours},
    };

    #[test]
    fn eng_162_button_clicks_on_press_and_release_inside() {
        let mut harness = Harness::new();
        let mut button = Button::new("Apply");
        let rect = Rect::new(10.0, 10.0, 80.0, 22.0);
        let mut show = |harness: &mut Harness, input| harness.frame(input, |ui| button.show(ui, rect)).0;
        assert!(!show(&mut harness, press_at(20.0, 20.0)));
        assert!(!show(&mut harness, held_at(25.0, 20.0)));
        assert!(show(&mut harness, release_at(25.0, 20.0)));
        // Released outside: no click.
        assert!(!show(&mut harness, press_at(20.0, 20.0)));
        assert!(!show(&mut harness, release_at(200.0, 20.0)));
        // Pressed outside and released inside: no click.
        assert!(!show(&mut harness, press_at(200.0, 20.0)));
        assert!(!show(&mut harness, release_at(20.0, 20.0)));
        // A disabled button never clicks and draws in the disabled text colour.
        button.enabled = false;
        assert!(!harness.frame(press_at(20.0, 20.0), |ui| button.show(ui, rect)).0);
        let (clicked, list) = harness.frame(release_at(20.0, 20.0), |ui| button.show(ui, rect));
        assert!(!clicked);
        assert!(
            list.quads
                .iter()
                .any(|quad| quad.colour == harness.theme().colours.text_disabled)
        );
        button.enabled = true;
        // Hovering draws the hover colour.
        let (_, list) = harness.frame(move_to(20.0, 20.0), |ui| button.show(ui, rect));
        assert!(solid_colours(&list).contains(&harness.theme().colours.control_hover));
    }
}
