//! The status line along the bottom of a tool window.

use crate::{geom::Rect, paint::Align, ui::Ui};

/// How a status message should read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusLevel {
    #[default]
    Info,
    Warning,
    Error,
}

/// One line of status text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatusLine {
    text: String,
    level: StatusLevel,
}

/// Warning and error backgrounds; information uses the theme's status colour.
const WARNING: u32 = 0xff8a_6d00;
const ERROR: u32 = 0xffa1_2622;

impl StatusLine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows `text` at `level`. Line breaks become spaces: the line holds one line.
    pub fn set(&mut self, level: StatusLevel, text: impl Into<String>) {
        self.text = text.into().replace(['\r', '\n'], " ");
        self.level = level;
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn level(&self) -> StatusLevel {
        self.level
    }

    /// Draws the line.
    pub fn show(&self, ui: &mut Ui<'_>, rect: Rect) {
        let colours = ui.theme().colours;
        let padding = ui.px(ui.theme().metrics.padding);
        let fill = match self.level {
            StatusLevel::Info => colours.status,
            StatusLevel::Warning => WARNING,
            StatusLevel::Error => ERROR,
        };
        let painter = ui.painter();
        painter.fill(rect, fill);
        let text = Rect::new(rect.x + padding, rect.y, rect.w - 2.0 * padding, rect.h);
        painter.text(text, &self.text, colours.text, Align::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::{ERROR, StatusLevel, StatusLine};
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, glyphs, move_to, solid_colours},
    };

    #[test]
    fn eng_162_status_line_shows_one_line_of_text_at_its_level() {
        let mut status = StatusLine::new();
        status.set(StatusLevel::Error, "Load failed:\nno data");
        assert_eq!(status.text(), "Load failed: no data");
        assert_eq!(status.level(), StatusLevel::Error);
        let mut harness = Harness::new();
        let rect = Rect::new(0.0, 578.0, 800.0, 22.0);
        let (_, list) = harness.frame(move_to(0.0, 0.0), |ui| status.show(ui, rect));
        assert_eq!(solid_colours(&list), [ERROR]);
        let drawn = glyphs(&list, harness.theme().colours.text);
        // One glyph for each letter: the text has no ligatures.
        assert_eq!(drawn, "Loadfailed:nodata".len());
        status.set(StatusLevel::Info, "Ready");
        let (_, list) = harness.frame(move_to(0.0, 0.0), |ui| status.show(ui, rect));
        assert_eq!(solid_colours(&list), [harness.theme().colours.status]);
    }
}
