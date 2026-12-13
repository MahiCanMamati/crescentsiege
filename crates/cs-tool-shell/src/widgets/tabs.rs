//! A tab strip.

use crate::{geom::Rect, paint::Align, ui::Ui};

/// What a tab strip did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TabsResponse {
    /// The newly selected tab, when a click switched tabs.
    pub changed: Option<usize>,
    /// The space below the strip, for the selected tab's content.
    pub body: Rect,
}

/// A row of tabs with one selected.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tabs {
    pub titles: Vec<String>,
    pub selected: usize,
}

impl Tabs {
    #[must_use]
    pub fn new(titles: Vec<String>) -> Self {
        Self { titles, selected: 0 }
    }

    /// Draws the strip at the top of `rect`; a press on a tab selects it.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> TabsResponse {
        let theme = ui.theme().clone();
        let colours = theme.colours;
        let padding = ui.px(theme.metrics.padding);
        let underline = ui.px(2.0);
        let (strip, body) = rect.split_top(ui.px(theme.metrics.row_height));
        let mut tabs = Vec::with_capacity(self.titles.len());
        let mut x = strip.x;
        for title in &self.titles {
            let width = (ui.painter().measure(title).width + 4.0 * padding).ceil();
            tabs.push(Rect::new(x, strip.y, width, strip.h));
            x += width;
        }
        let mut response = TabsResponse { changed: None, body };
        if let Some(index) = tabs.iter().position(|tab| ui.pressed(*tab))
            && index != self.selected
        {
            self.selected = index;
            response.changed = Some(index);
        }
        let painter = ui.painter();
        painter.fill(strip, colours.header);
        painter.push_clip(strip);
        for (index, (title, tab)) in self.titles.iter().zip(&tabs).enumerate() {
            if index == self.selected {
                painter.fill(*tab, colours.panel);
                painter.fill(tab.split_bottom(underline).1, colours.accent);
            }
            let colour = if index == self.selected {
                colours.text
            } else {
                colours.text_dim
            };
            painter.text(*tab, title, colour, Align::Centre);
        }
        painter.pop_clip();
        response
    }
}

#[cfg(test)]
mod tests {
    use super::Tabs;
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, fills, move_to, press_at},
    };

    #[test]
    fn eng_162_tabs_switch_on_click_and_mark_the_selected_tab() {
        let mut harness = Harness::new();
        let mut tabs = Tabs::new(vec!["One".into(), "Two".into(), "Three".into()]);
        let rect = Rect::new(0.0, 0.0, 400.0, 300.0);
        let (response, list) = harness.frame(move_to(0.0, 100.0), |ui| tabs.show(ui, rect));
        assert_eq!(response.changed, None);
        assert_eq!(response.body, Rect::new(0.0, 22.0, 400.0, 278.0));
        // The first tab starts at x 0 and carries the accent underline.
        let accent = harness.theme().colours.accent;
        let underlines: Vec<_> = fills(&list)
            .into_iter()
            .filter(|(_, colour)| *colour == accent)
            .collect();
        assert_eq!(underlines.len(), 1);
        let [left, top, first_right, bottom] = underlines[0].0;
        assert_eq!((left, top, bottom), (0.0, 20.0, 22.0));
        // A press on the second tab (just right of the first) selects it.
        let (response, list) = harness.frame(press_at(f64::from(first_right) + 2.0, 10.0), |ui| {
            tabs.show(ui, rect)
        });
        assert_eq!(response.changed, Some(1));
        assert_eq!(tabs.selected, 1);
        let underline = fills(&list)
            .into_iter()
            .find(|(_, colour)| *colour == accent)
            .unwrap();
        assert_eq!(underline.0[0], first_right);
        // Pressing the selected tab or below the strip changes nothing.
        let (response, _) = harness.frame(press_at(f64::from(first_right) + 2.0, 10.0), |ui| {
            tabs.show(ui, rect)
        });
        assert_eq!(response.changed, None);
        let (response, _) = harness.frame(press_at(5.0, 100.0), |ui| tabs.show(ui, rect));
        assert_eq!(response.changed, None);
        assert_eq!(tabs.selected, 1);
    }
}
