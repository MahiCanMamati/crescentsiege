//! A tour of the tool shell: nested panes, every widget, a table of 100,000 rows, a
//! solid-colour viewport and, given a folder package, a viewer pane.
//!
//! Run with `cargo run -p cs-tool-shell --example demo [-- <package-folder>]`. With a folder
//! package the "Viewer" tab shows its first mesh (or its HUD set when it has none); drag to
//! orbit, middle-drag to pan and scroll to zoom.

use std::path::Path;

use cs_pack_core::{AssetKind, Limits, Role};
use cs_tool_shell::{
    Axis, Button, CheckBox, Column, List, PaneId, PaneTree, PickButton, PickKind, PickRequest, ProgressBar,
    Rect, RowSource, ShellConfig, SolidColourPane, SortOrder, StatusLevel, StatusLine, Table, Tabs,
    TextField, ToolApp, Tree, TreeNode, Ui, ViewerPane, ViewportId,
};
use cs_viewer::viewport::{Subject, ViewportConfig};

const SIDE: PaneId = PaneId(1);
const MAIN: PaneId = PaneId(2);
const BOTTOM: PaneId = PaneId(3);

/// 100,000 generated rows; the table asks only for the rows it shows.
struct Numbers {
    descending: bool,
    by_square: bool,
}

impl Numbers {
    fn value(&self, row: usize) -> usize {
        if self.descending { 99_999 - row } else { row }
    }
}

impl RowSource for Numbers {
    fn row_count(&self) -> usize {
        100_000
    }

    fn cell(&mut self, row: usize, column: usize) -> String {
        let value = self.value(row);
        match column {
            0 => format!("Row {value}"),
            1 => value.to_string(),
            _ => (value * value).to_string(),
        }
    }

    fn sort(&mut self, column: usize, order: SortOrder) -> bool {
        // Both number columns follow the row number, so sorting is a direction flip.
        self.by_square = column == 2;
        self.descending = order == SortOrder::Descending;
        column > 0
    }
}

struct Demo {
    panes: PaneTree,
    tabs: Tabs,
    name: TextField,
    grid: CheckBox,
    apply: Button,
    browse: PickButton,
    list: List,
    tree: Tree,
    table: Table,
    rows: Numbers,
    progress: ProgressBar,
    status: StatusLine,
    viewport: Option<ViewportId>,
    /// The viewer pane waiting to be added on the first frame, then its ID.
    viewer: Option<ViewerPane>,
    viewer_id: Option<ViewportId>,
}

/// A viewer pane on the folder package at `path`, showing its first mesh or else its HUD set.
fn viewer_pane(path: &Path) -> Result<ViewerPane, String> {
    let package =
        cs_viewer::package::open_folder(path, Limits::default()).map_err(|error| error.to_string())?;
    let mesh = package
        .resolver
        .assets_for(Role::Both)
        .map(|asset| asset.entry())
        .find(|entry| entry.kind == AssetKind::Mesh)
        .map(|entry| entry.id.clone());
    // The pane replaces the format with its texture's on its first frame.
    let config =
        ViewportConfig::new(package, wgpu::TextureFormat::Rgba8Unorm).map_err(|error| error.to_string())?;
    let mut pane = ViewerPane::new(config);
    pane.set_subject(mesh.map_or(
        Subject::HudSet {
            set: None,
            ui_scale: None,
            all_windows: false,
        },
        Subject::Model,
    ));
    Ok(pane)
}

impl Demo {
    fn new(viewer: Option<ViewerPane>) -> Self {
        let mut panes = PaneTree::new(SIDE);
        panes.split(SIDE, Axis::Horizontal, 0.3, MAIN);
        panes.split(MAIN, Axis::Vertical, 0.65, BOTTOM);
        let mut name = TextField::new("");
        name.placeholder = "Name".into();
        Self {
            panes,
            tabs: Tabs::new(if viewer.is_some() {
                vec![
                    "Table".into(),
                    "Viewport".into(),
                    "Controls".into(),
                    "Viewer".into(),
                ]
            } else {
                vec!["Table".into(), "Viewport".into(), "Controls".into()]
            }),
            name,
            grid: CheckBox::new("Show grid", true),
            apply: Button::new("Apply"),
            browse: PickButton::new("Browse...", PickKind::Folder, PickRequest::default()),
            list: List::new((1..=200).map(|index| format!("Item {index}")).collect()),
            tree: Tree::new(vec![
                TreeNode::new("Folder A").with_children(vec![
                    TreeNode::new("First"),
                    TreeNode::new("Second").with_children(vec![TreeNode::new("Nested")]),
                ]),
                TreeNode::new("Folder B").with_children(vec![TreeNode::new("Third")]),
            ]),
            table: Table::new(vec![
                Column::new("Name", 160.0),
                Column::new("Value", 120.0),
                Column::new("Square", 160.0),
            ]),
            rows: Numbers {
                descending: false,
                by_square: false,
            },
            progress: ProgressBar::new(),
            status: StatusLine::new(),
            viewport: None,
            viewer,
            viewer_id: None,
        }
    }

    fn viewer(&mut self, ui: &mut Ui<'_>, rect: Rect) {
        let Some(id) = self.viewer_id else { return };
        ui.viewport(id, rect);
        if let Some(pane) = ui.viewports().get_mut::<ViewerPane>(id) {
            let state = match pane.error() {
                Some(error) => format!("Viewer: {error}"),
                None => format!("Viewer: {:?}", pane.state()),
            };
            self.status.set(StatusLevel::Info, state);
        }
    }

    fn side(&mut self, ui: &mut Ui<'_>, rect: Rect) {
        let half = (rect.h / 2.0).round();
        let (top, bottom) = rect.split_top(half);
        if let Some(index) = self.list.show(ui, top).selected {
            self.status
                .set(StatusLevel::Info, format!("Selected item {}", index + 1));
        }
        let response = self.tree.show(ui, bottom);
        if let Some((path, expanded)) = response.toggled {
            let verb = if expanded { "Expanded" } else { "Collapsed" };
            self.status
                .set(StatusLevel::Info, format!("{verb} node {path:?}"));
        }
    }

    fn controls(&mut self, ui: &mut Ui<'_>, rect: Rect) {
        let row = ui.px(ui.theme().metrics.row_height);
        let gap = ui.px(ui.theme().metrics.padding);
        let area = rect.shrink(gap);
        let (line, rest) = area.split_top(row);
        let (field, button) = line.split_right(ui.px(90.0));
        let response = self
            .name
            .show(ui, Rect::new(field.x, field.y, field.w - gap, field.h));
        if response.submitted || self.apply.show(ui, button) {
            self.status
                .set(StatusLevel::Info, format!("Applied name {:?}", self.name.text()));
        }
        let (_, rest) = rest.split_top(gap);
        let (line, rest) = rest.split_top(row);
        if let Some(checked) = self.grid.show(ui, line) {
            self.status.set(
                StatusLevel::Info,
                format!("Grid {}", if checked { "on" } else { "off" }),
            );
        }
        let (_, rest) = rest.split_top(gap);
        let (line, _) = rest.split_top(row);
        let (button, label) = line.split_left(ui.px(110.0));
        if let Some(path) = self.browse.show(ui, button) {
            self.status
                .set(StatusLevel::Info, format!("Picked {}", path.display()));
        }
        let text = if ui.has_picker() {
            "The host supplied a picker."
        } else {
            "No picker: the host supplied none."
        };
        let colour = ui.theme().colours.text_dim;
        ui.painter().text(
            Rect::new(label.x + gap, label.y, label.w, label.h),
            text,
            colour,
            Default::default(),
        );
    }

    fn bottom(&mut self, ui: &mut Ui<'_>, rect: Rect) {
        let row = ui.px(ui.theme().metrics.row_height);
        let (rest, status) = rect.split_bottom(row);
        let (_, bar) = rest.split_bottom(row);
        let fraction = (self.progress.value() + 0.002) % 1.0;
        self.progress.set(fraction);
        self.progress.show(ui, bar.shrink(ui.px(4.0)));
        self.status.show(ui, status);
    }
}

impl ToolApp for Demo {
    fn frame(&mut self, ui: &mut Ui<'_>) {
        let viewport = *self
            .viewport
            .get_or_insert_with(|| ui.viewports().add(Box::new(SolidColourPane::new(0xff2e_5e8c))));
        if let Some(pane) = self.viewer.take() {
            self.viewer_id = Some(ui.viewports().add(Box::new(pane)));
        }
        let bounds = ui.bounds();
        let background = ui.theme().colours.background;
        ui.painter().fill(bounds, background);
        let layout = self.panes.show(ui, bounds);
        for (pane, rect) in layout.panes {
            match pane {
                SIDE => self.side(ui, rect),
                MAIN => {
                    let body = self.tabs.show(ui, rect).body;
                    match self.tabs.selected {
                        0 => {
                            if let Some((column, order)) = self.table.show(ui, body, &mut self.rows).sorted {
                                let what = if self.rows.by_square { "square" } else { "value" };
                                self.status.set(
                                    StatusLevel::Info,
                                    format!("Sorted column {column} by {what}, {order:?}"),
                                );
                            }
                        }
                        1 => {
                            ui.viewport(viewport, body);
                        }
                        2 => self.controls(ui, body),
                        _ => self.viewer(ui, body),
                    }
                }
                _ => self.bottom(ui, rect),
            }
        }
    }
}

fn main() {
    let mut config = ShellConfig::new("Tool shell demo");
    config.app_id = Some("tool-shell-demo".into());
    let viewer = match std::env::args_os().nth(1) {
        Some(path) => match viewer_pane(Path::new(&path)) {
            Ok(pane) => Some(pane),
            Err(error) => {
                eprintln!("demo: cannot open {}: {error}", Path::new(&path).display());
                std::process::exit(1);
            }
        },
        None => None,
    };
    let mut demo = Demo::new(viewer);
    if let Err(error) = cs_tool_shell::run(config, &mut demo) {
        eprintln!("demo: {error}");
        std::process::exit(1);
    }
}
