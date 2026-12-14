//! The tool shell (ENG-162): a small windowed app frame for tools, on the platform layer's window
//! and the engine's UI system.
//!
//! A tool implements [`ToolApp`] and calls [`run`]. Each frame it lays out [`PaneTree`] panes,
//! shows widgets (buttons, text fields, check boxes, tabs, lists, tables over a virtual
//! [`RowSource`], trees, progress bars, a status line) and [`ViewportPane`]s, in which any
//! renderer draws; a [`ViewerPane`] shows the engine's embeddable viewport
//! ([`cs_viewer::viewport::Viewport`], ENG-160) with the camera on the pointer. Everything draws
//! with a neutral built-in [`Theme`] that needs no content package. The shell has no file picker
//! of its own; a host may supply a [`Picker`], which the shell asks off the UI thread.
//!
//! The shell never blocks its frame on the host (Q-1831): a pick is answered in a later frame,
//! the viewer pane's viewport prepares its package on its own threads, and a frame timer logs any
//! frame longer than the host's threshold with where its time went ([`FrameTimes`]).
//!
//! Widgets keep their own state and draw into a UI draw list through a [`Ui`], so they also run
//! headless: build a [`Context`], call [`Context::frame`] with sampled input, and inspect the
//! draw list.

pub mod geom;
pub mod paint;
pub mod panes;
pub mod picker;
pub mod shell;
pub mod theme;
pub mod ui;
pub mod viewer;
pub mod viewport;
pub mod widgets;

pub use geom::Rect;
pub use panes::{Axis, PaneId, PaneLayout, PaneTree};
pub use picker::{FileFilter, PendingPick, PickButton, PickKind, PickRequest, Picker};
pub use shell::{DEFAULT_FRAME_THRESHOLD, FrameTimes, ShellConfig, ShellError, ToolApp, run};
pub use theme::Theme;
pub use ui::{Context, FrameOutput, HeadlessPlatform, Ui, WidgetId};
pub use viewer::{CameraDrag, CameraMove, ViewerPane};
pub use viewport::{
    PointerButton, SolidColourPane, ViewportId, ViewportInput, ViewportPane, ViewportTarget, Viewports,
};
pub use widgets::{
    Button, CheckBox, Column, List, ProgressBar, RowSource, SortOrder, StatusLevel, StatusLine, Table, Tabs,
    TextField, Tree, TreeNode, VecRows,
};

/// The version of the shell and viewport API (ENG-163). The API is versioned with the engine: it
/// carries the engine's version, a tool pins an engine release tag, and breaking changes are named
/// in the engine's release notes.
pub const API_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;
