//! A table over a virtual row source: columns, click-to-sort headers, and only the rows on screen
//! read from the source, so a source with 100,000 rows costs what its visible rows cost.

use std::cmp::Ordering;

use crate::{geom::Rect, paint::Align, ui::Ui};

use super::Scroll;

/// A sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Ascending,
    Descending,
}

/// The rows of a table. The table asks only for the rows it draws.
pub trait RowSource {
    /// How many rows there are.
    fn row_count(&self) -> usize;

    /// The text of one cell. `row` counts in the current sort order.
    fn cell(&mut self, row: usize, column: usize) -> String;

    /// Puts the rows in order by `column`. Returns false when the source cannot sort by it; the
    /// table then keeps its previous order.
    fn sort(&mut self, column: usize, order: SortOrder) -> bool {
        let _ = (column, order);
        false
    }
}

/// A table column.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub title: String,
    /// Width in logical pixels.
    pub width: f32,
    /// Whether a click on the header sorts by this column.
    pub sortable: bool,
}

impl Column {
    #[must_use]
    pub fn new(title: impl Into<String>, width: f32) -> Self {
        Self {
            title: title.into(),
            width,
            sortable: true,
        }
    }
}

/// What a table did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TableResponse {
    /// The newly selected row, when a click changed the selection.
    pub selected: Option<usize>,
    /// A row double-clicked.
    pub activated: Option<usize>,
    /// The new sort, when a header click sorted the rows.
    pub sorted: Option<(usize, SortOrder)>,
}

/// A table: a header row and scrolling rows from a [`RowSource`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Table {
    pub columns: Vec<Column>,
    /// The selected row, in the current sort order. Sorting clears it.
    pub selected: Option<usize>,
    /// The column and direction the rows are sorted by.
    pub sort: Option<(usize, SortOrder)>,
    pub scroll: Scroll,
}

impl Table {
    #[must_use]
    pub fn new(columns: Vec<Column>) -> Self {
        Self {
            columns,
            ..Self::default()
        }
    }

    /// Draws the table. A header click sorts (again reverses), a row click selects, a double
    /// click activates, the wheel and the bar scroll.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect, source: &mut dyn RowSource) -> TableResponse {
        let theme = ui.theme().clone();
        let colours = theme.colours;
        let row = ui.px(theme.metrics.row_height);
        let padding = ui.px(theme.metrics.padding);
        let (header, body) = rect.split_top(row);
        let (area, track) = body.split_right(ui.px(theme.metrics.scrollbar));
        let rows = source.row_count();
        self.scroll.show(ui, area, track, rows as f32 * row, row);
        let mut response = TableResponse::default();
        let widths: Vec<f32> = self.columns.iter().map(|column| ui.px(column.width)).collect();
        let pointer = ui.pointer();
        let press = ui.input().left.press;

        // Header: sort on press.
        if press
            && ui.hovered(header)
            && let Some([x, _]) = pointer
            && let Some(column) = column_at(&widths, x - header.x)
            && self.columns.get(column).is_some_and(|column| column.sortable)
        {
            let order = match self.sort {
                Some((sorted, SortOrder::Ascending)) if sorted == column => SortOrder::Descending,
                _ => SortOrder::Ascending,
            };
            if source.sort(column, order) {
                self.sort = Some((column, order));
                self.selected = None;
                response.sorted = Some((column, order));
            }
        }

        // Rows: select on press.
        if press
            && ui.hovered(area)
            && let Some([_, y]) = pointer
        {
            let index = ((y - area.y + self.scroll.offset) / row).floor();
            if index >= 0.0 && (index as usize) < rows {
                let index = index as usize;
                if self.selected != Some(index) {
                    self.selected = Some(index);
                    response.selected = Some(index);
                }
                if ui.input().left.double {
                    response.activated = Some(index);
                }
            }
        }

        let painter = ui.painter();
        painter.fill(header, colours.header);
        painter.push_clip(header);
        let mut x = header.x;
        for (index, (column, width)) in self.columns.iter().zip(&widths).enumerate() {
            let cell = Rect::new(x, header.y, *width, header.h);
            let mut text = Rect::new(cell.x + padding, cell.y, cell.w - 2.0 * padding, cell.h);
            if let Some((sorted, order)) = self.sort
                && sorted == index
            {
                let size = (row / 4.0).round();
                let (rest, arrow) = text.split_right(size * 2.0);
                text = rest;
                let mid_x = arrow.x + size;
                let mid_y = arrow.y + arrow.h / 2.0;
                let points = match order {
                    SortOrder::Ascending => [
                        [mid_x - size, mid_y + size / 2.0],
                        [mid_x + size, mid_y + size / 2.0],
                        [mid_x, mid_y - size / 2.0],
                    ],
                    SortOrder::Descending => [
                        [mid_x - size, mid_y - size / 2.0],
                        [mid_x + size, mid_y - size / 2.0],
                        [mid_x, mid_y + size / 2.0],
                    ],
                };
                painter.triangle(points, colours.text);
            }
            painter.text(text, &column.title, colours.text, Align::Left);
            painter.fill(Rect::new(cell.right() - 1.0, cell.y, 1.0, cell.h), colours.border);
            x += width;
        }
        painter.pop_clip();

        painter.fill(area, colours.panel);
        painter.push_clip(area);
        let first = (self.scroll.offset / row).floor().max(0.0) as usize;
        let end = (((self.scroll.offset + area.h) / row).ceil().max(0.0) as usize).min(rows);
        for index in first..end {
            let y = area.y + index as f32 * row - self.scroll.offset;
            let line = Rect::new(area.x, y, area.w, row);
            if self.selected == Some(index) {
                painter.fill(line, colours.selection);
            } else if index % 2 == 1 {
                painter.fill(line, colours.panel_alt);
            }
            let mut x = area.x;
            for (column, width) in widths.iter().enumerate() {
                if x >= area.right() {
                    break;
                }
                let cell = Rect::new(x + padding, y, width - 2.0 * padding, row);
                let text = source.cell(index, column);
                painter.text(cell, &text, colours.text, Align::Left);
                x += width;
            }
        }
        painter.pop_clip();
        response
    }
}

fn column_at(widths: &[f32], x: f32) -> Option<usize> {
    let mut left = 0.0;
    for (index, width) in widths.iter().enumerate() {
        if x >= left && x < left + width {
            return Some(index);
        }
        left += width;
    }
    None
}

/// Rows held in memory, sortable by any column: numbers compare as numbers, other text as text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VecRows {
    rows: Vec<Vec<String>>,
    order: Vec<usize>,
}

impl VecRows {
    #[must_use]
    pub fn new(rows: Vec<Vec<String>>) -> Self {
        let order = (0..rows.len()).collect();
        Self { rows, order }
    }

    /// A row in the current order.
    #[must_use]
    pub fn row(&self, row: usize) -> Option<&[String]> {
        self.rows.get(*self.order.get(row)?).map(Vec::as_slice)
    }
}

fn compare_cells(a: &str, b: &str) -> Ordering {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => a.total_cmp(&b),
        _ => a.cmp(b),
    }
}

impl RowSource for VecRows {
    fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn cell(&mut self, row: usize, column: usize) -> String {
        self.row(row)
            .and_then(|cells| cells.get(column))
            .cloned()
            .unwrap_or_default()
    }

    fn sort(&mut self, column: usize, order: SortOrder) -> bool {
        let rows = &self.rows;
        let key = |index: &usize| {
            rows.get(*index)
                .and_then(|row| row.get(column))
                .map_or("", String::as_str)
        };
        self.order.sort_by(|a, b| {
            let ordering = compare_cells(key(a), key(b));
            match order {
                SortOrder::Ascending => ordering,
                SortOrder::Descending => ordering.reverse(),
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Column, RowSource, SortOrder, Table, VecRows};
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, double_at, glyphs, move_to, press_at, wheel_at},
    };

    /// 100,000 rows that record which rows the table read.
    struct Counting {
        reads: BTreeSet<usize>,
        sorted: Option<(usize, SortOrder)>,
    }

    impl RowSource for Counting {
        fn row_count(&self) -> usize {
            100_000
        }

        fn cell(&mut self, row: usize, column: usize) -> String {
            self.reads.insert(row);
            format!("{row}:{column}")
        }

        fn sort(&mut self, column: usize, order: SortOrder) -> bool {
            self.sorted = Some((column, order));
            column == 0
        }
    }

    fn table() -> Table {
        Table::new(vec![Column::new("Name", 150.0), Column::new("Size", 100.0)])
    }

    #[test]
    fn eng_162_table_reads_only_visible_rows_of_100000_while_scrolling() {
        let mut harness = Harness::new();
        let mut table = table();
        let mut source = Counting {
            reads: BTreeSet::new(),
            sorted: None,
        };
        // A header row of 22 and a body of 220: ten rows on screen.
        let rect = Rect::new(0.0, 0.0, 300.0, 242.0);
        harness.frame(move_to(50.0, 100.0), |ui| table.show(ui, rect, &mut source));
        assert_eq!(source.reads, (0..10).collect());
        source.reads.clear();
        // One wheel step down: three rows.
        harness.frame(wheel_at(50.0, 100.0, -1.0), |ui| {
            table.show(ui, rect, &mut source)
        });
        assert_eq!(source.reads, (3..13).collect());
        source.reads.clear();
        // Far down the table, still only the rows on screen, and never past the end.
        table.scroll.offset = 50_000.0 * 22.0 + 11.0;
        harness.frame(move_to(50.0, 100.0), |ui| table.show(ui, rect, &mut source));
        assert_eq!(source.reads, (50_000..50_011).collect());
        source.reads.clear();
        harness.frame(wheel_at(50.0, 100.0, -1_000_000.0), |ui| {
            table.show(ui, rect, &mut source)
        });
        assert_eq!(source.reads, (99_990..100_000).collect());
        // A click selects the row under the pointer, counted from the scrolled top.
        let (response, _) = harness.frame(press_at(50.0, 30.0), |ui| table.show(ui, rect, &mut source));
        assert_eq!(response.selected, Some(99_990));
        let (response, _) = harness.frame(double_at(50.0, 30.0), |ui| table.show(ui, rect, &mut source));
        assert_eq!(response.activated, Some(99_990));
    }

    #[test]
    fn eng_162_table_header_click_sorts_and_reverses_by_column() {
        let mut harness = Harness::new();
        let mut table = table();
        let mut rows = VecRows::new(vec![
            vec!["beta".into(), "10".into()],
            vec!["alpha".into(), "9".into()],
            vec!["gamma".into(), "100".into()],
        ]);
        let rect = Rect::new(0.0, 0.0, 300.0, 200.0);
        table.selected = Some(1);
        // Press on the "Size" header (x 150 to 250): ascending, numbers as numbers.
        let (response, list) = harness.frame(press_at(200.0, 10.0), |ui| table.show(ui, rect, &mut rows));
        assert_eq!(response.sorted, Some((1, SortOrder::Ascending)));
        assert_eq!(table.sort, Some((1, SortOrder::Ascending)));
        assert_eq!(table.selected, None);
        let names: Vec<_> = (0..3).map(|row| rows.cell(row, 0)).collect();
        assert_eq!(names, ["alpha", "beta", "gamma"]);
        // The sorted header shows an arrow.
        assert!(
            list.quads
                .iter()
                .any(|quad| quad.texture == cs_ui::draw::UiTexture::SolidTriangle)
        );
        // Again: descending.
        let (response, _) = harness.frame(press_at(200.0, 10.0), |ui| table.show(ui, rect, &mut rows));
        assert_eq!(response.sorted, Some((1, SortOrder::Descending)));
        let sizes: Vec<_> = (0..3).map(|row| rows.cell(row, 1)).collect();
        assert_eq!(sizes, ["100", "10", "9"]);
        // The name column sorts as text.
        harness.frame(press_at(20.0, 10.0), |ui| table.show(ui, rect, &mut rows));
        let names: Vec<_> = (0..3).map(|row| rows.cell(row, 0)).collect();
        assert_eq!(names, ["alpha", "beta", "gamma"]);
        // A source that refuses a column keeps the table's sort.
        let mut counting = Counting {
            reads: BTreeSet::new(),
            sorted: None,
        };
        let (response, _) = harness.frame(press_at(200.0, 10.0), |ui| table.show(ui, rect, &mut counting));
        assert_eq!(counting.sorted, Some((1, SortOrder::Ascending)));
        assert_eq!(response.sorted, None);
        assert_eq!(table.sort, Some((0, SortOrder::Ascending)));
        // Cell text is drawn.
        let (_, list) = harness.frame(move_to(0.0, 0.0), |ui| table.show(ui, rect, &mut rows));
        assert!(glyphs(&list, harness.theme().colours.text) > 0);
    }
}
