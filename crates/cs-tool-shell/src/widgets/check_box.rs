//! A check box with a label.

use crate::{geom::Rect, paint::Align, ui::Ui};

use super::Press;

/// A check box; clicking the box or its label toggles it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckBox {
    pub label: String,
    pub checked: bool,
    pub enabled: bool,
    press: Press,
}

impl CheckBox {
    #[must_use]
    pub fn new(label: impl Into<String>, checked: bool) -> Self {
        Self {
            label: label.into(),
            checked,
            enabled: true,
            press: Press::default(),
        }
    }

    /// Draws the check box; returns the new state when a click toggled it.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> Option<bool> {
        let toggled = self.press.update(ui, rect, self.enabled);
        if toggled {
            self.checked = !self.checked;
        }
        let hovered = ui.hovered(rect);
        let colours = ui.theme().colours;
        let side = ui.px(ui.theme().metrics.check_size).min(rect.h);
        let gap = ui.px(ui.theme().metrics.padding);
        let border = ui.px(1.0);
        let mark = ui.px(3.0);
        let boxed = Rect::new(rect.x, rect.y + (rect.h - side) / 2.0, side, side);
        let text = if self.enabled {
            colours.text
        } else {
            colours.text_disabled
        };
        let painter = ui.painter();
        painter.fill(boxed, colours.field);
        let edge = if hovered && self.enabled {
            colours.accent
        } else {
            colours.border
        };
        painter.outline(boxed, border, edge);
        if self.checked {
            painter.fill(boxed.shrink(mark), colours.accent);
        }
        let label = Rect::new(
            boxed.right() + gap,
            rect.y,
            rect.right() - boxed.right() - gap,
            rect.h,
        );
        painter.text(label, &self.label, text, Align::Left);
        toggled.then_some(self.checked)
    }
}

#[cfg(test)]
mod tests {
    use super::CheckBox;
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, fills, press_at, release_at},
    };

    #[test]
    fn eng_162_check_box_toggles_on_click_and_draws_its_mark() {
        let mut harness = Harness::new();
        let mut check = CheckBox::new("Show grid", false);
        let rect = Rect::new(0.0, 0.0, 120.0, 22.0);
        harness.frame(press_at(5.0, 10.0), |ui| check.show(ui, rect));
        let (toggled, list) = harness.frame(release_at(60.0, 10.0), |ui| check.show(ui, rect));
        assert_eq!(toggled, Some(true));
        assert!(check.checked);
        // The mark fills the box 3 pixels in from its edge.
        let mark = ([3.0, 7.0, 11.0, 15.0], harness.theme().colours.accent);
        assert!(fills(&list).contains(&mark));
        harness.frame(press_at(5.0, 10.0), |ui| check.show(ui, rect));
        let (toggled, list) = harness.frame(release_at(5.0, 10.0), |ui| check.show(ui, rect));
        assert_eq!(toggled, Some(false));
        assert!(!fills(&list).contains(&mark));
        assert!(!check.checked);
        check.enabled = false;
        harness.frame(press_at(5.0, 10.0), |ui| check.show(ui, rect));
        let (toggled, _) = harness.frame(release_at(5.0, 10.0), |ui| check.show(ui, rect));
        assert_eq!(toggled, None);
        assert!(!check.checked);
    }
}
