//! A progress bar.

use crate::{geom::Rect, paint::Align, ui::Ui};

/// A horizontal bar filled to a fraction from 0 to 1, with an optional label.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProgressBar {
    value: f32,
    /// Text over the bar; without one the bar shows the percentage.
    pub label: Option<String>,
}

impl ProgressBar {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the fraction done, clamped to 0 to 1; a value that is not a number counts as 0.
    pub fn set(&mut self, value: f32) {
        self.value = if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        };
    }

    #[must_use]
    pub fn value(&self) -> f32 {
        self.value
    }

    /// Draws the bar.
    pub fn show(&self, ui: &mut Ui<'_>, rect: Rect) {
        let colours = ui.theme().colours;
        let border = ui.px(1.0);
        let text = self
            .label
            .clone()
            .unwrap_or_else(|| format!("{:.0} %", self.value * 100.0));
        let painter = ui.painter();
        painter.fill(rect, colours.track);
        let inner = rect.shrink(border);
        painter.fill(
            Rect::new(inner.x, inner.y, (inner.w * self.value).round(), inner.h),
            colours.accent,
        );
        painter.outline(rect, border, colours.border);
        painter.text(rect, &text, colours.text, Align::Centre);
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressBar;
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, fills, move_to},
    };

    #[test]
    fn eng_162_progress_clamps_its_value_and_fills_in_proportion() {
        let mut bar = ProgressBar::new();
        bar.set(1.5);
        assert_eq!(bar.value(), 1.0);
        bar.set(-0.5);
        assert_eq!(bar.value(), 0.0);
        bar.set(f32::NAN);
        assert_eq!(bar.value(), 0.0);
        bar.set(0.25);
        assert_eq!(bar.value(), 0.25);
        let mut harness = Harness::new();
        let (_, list) = harness.frame(move_to(0.0, 0.0), |ui| {
            bar.show(ui, Rect::new(0.0, 0.0, 202.0, 20.0))
        });
        let accent = harness.theme().colours.accent;
        assert!(fills(&list).contains(&([1.0, 1.0, 51.0, 19.0], accent)));
    }
}
