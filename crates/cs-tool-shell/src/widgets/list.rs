//! A scrolling list of text rows with one selected row.

use crate::{geom::Rect, paint::Align, ui::Ui};

use super::Scroll;

/// What a list did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListResponse {
    /// The newly selected row, when a click changed the selection.
    pub selected: Option<usize>,
    /// A row double-clicked.
    pub activated: Option<usize>,
}

/// A list of text rows. Only the rows on screen are drawn.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct List {
    pub items: Vec<String>,
    pub selected: Option<usize>,
    pub scroll: Scroll,
}

impl List {
    #[must_use]
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items,
            ..Self::default()
        }
    }

    /// Draws the list; a click selects a row, a double click activates it, the wheel scrolls.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> ListResponse {
        let theme = ui.theme().clone();
        let row = ui.px(theme.metrics.row_height);
        let padding = ui.px(theme.metrics.padding);
        let (area, track) = rect.split_right(ui.px(theme.metrics.scrollbar));
        let content = self.items.len() as f32 * row;
        self.scroll.show(ui, area, track, content, row);
        let mut response = ListResponse::default();
        let hit = ui
            .pointer()
            .filter(|_| ui.hovered(area))
            .map(|[_, y]| ((y - area.y + self.scroll.offset) / row).floor())
            .filter(|index| *index >= 0.0)
            .map(|index| index as usize)
            .filter(|&index| index < self.items.len());
        if ui.input().left.press
            && let Some(index) = hit
        {
            if self.selected != Some(index) {
                self.selected = Some(index);
                response.selected = Some(index);
            }
            if ui.input().left.double {
                response.activated = Some(index);
            }
        }
        let colours = theme.colours;
        let painter = ui.painter();
        painter.fill(area, colours.panel);
        painter.push_clip(area);
        let first = (self.scroll.offset / row).floor().max(0.0) as usize;
        let shown = (area.h / row).ceil() as usize + 1;
        for (index, item) in self.items.iter().enumerate().skip(first).take(shown) {
            let y = area.y + index as f32 * row - self.scroll.offset;
            let line = Rect::new(area.x, y, area.w, row);
            if self.selected == Some(index) {
                painter.fill(line, colours.selection);
            } else if index % 2 == 1 {
                painter.fill(line, colours.panel_alt);
            }
            let text = Rect::new(line.x + padding, line.y, line.w - 2.0 * padding, line.h);
            painter.text(text, item, colours.text, Align::Left);
        }
        painter.pop_clip();
        response
    }
}

#[cfg(test)]
mod tests {
    use super::List;
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, double_at, fills, press_at, release_at, wheel_at},
    };

    #[test]
    fn eng_162_list_selects_activates_and_scrolls() {
        let mut harness = Harness::new();
        let mut list = List::new((0..100).map(|index| format!("Item {index}")).collect());
        let rect = Rect::new(0.0, 0.0, 200.0, 110.0);
        // Row height 22: y 50 is the third row.
        let (response, list_draw) = harness.frame(press_at(20.0, 50.0), |ui| list.show(ui, rect));
        assert_eq!(response.selected, Some(2));
        assert_eq!(list.selected, Some(2));
        let selection = harness.theme().colours.selection;
        assert!(fills(&list_draw).contains(&([0.0, 44.0, 190.0, 66.0], selection)));
        harness.frame(release_at(20.0, 50.0), |ui| list.show(ui, rect));
        // Selecting the same row again reports no change; a double click activates it.
        let (response, _) = harness.frame(double_at(20.0, 50.0), |ui| list.show(ui, rect));
        assert_eq!(response.selected, None);
        assert_eq!(response.activated, Some(2));
        // One wheel step down scrolls three rows; the row under y 50 is now row 5.
        harness.frame(wheel_at(20.0, 50.0, -1.0), |ui| list.show(ui, rect));
        assert_eq!(list.scroll.offset, 66.0);
        let (response, _) = harness.frame(press_at(20.0, 50.0), |ui| list.show(ui, rect));
        assert_eq!(response.selected, Some(5));
        // Scrolling stops at the end; a click below the last row selects nothing.
        harness.frame(wheel_at(20.0, 50.0, -100.0), |ui| list.show(ui, rect));
        assert_eq!(list.scroll.offset, 100.0 * 22.0 - 110.0);
        list.items.truncate(1);
        list.scroll.offset = 0.0;
        let (response, _) = harness.frame(press_at(20.0, 100.0), |ui| list.show(ui, rect));
        assert_eq!(response.selected, None);
    }
}
