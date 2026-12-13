//! Folder and file pickers. The shell has none of its own (ENG-162): a host may supply one, and a
//! [`PickButton`] asks it when clicked.

use std::path::PathBuf;

use crate::{geom::Rect, ui::Ui, widgets::Button};

/// What to pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    Folder,
    File,
}

/// A named group of file extensions, such as "Images" with `png` and `jpg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    /// Extensions without the dot.
    pub extensions: Vec<String>,
}

/// What the host's picker should show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PickRequest {
    pub title: String,
    /// The folder to open in, if any.
    pub start: Option<PathBuf>,
    /// File filters; empty for any file. Folders ignore them.
    pub filters: Vec<FileFilter>,
}

/// A native folder and file picker supplied by the host. Both calls may block until the user
/// chooses; `None` means cancelled.
pub trait Picker {
    fn pick_folder(&mut self, request: &PickRequest) -> Option<PathBuf>;
    fn pick_file(&mut self, request: &PickRequest) -> Option<PathBuf>;
}

/// A button that asks the host's picker for a folder or file. Disabled when the host supplied no
/// picker.
#[derive(Debug, Clone)]
pub struct PickButton {
    pub button: Button,
    pub kind: PickKind,
    pub request: PickRequest,
    /// The last path picked.
    pub picked: Option<PathBuf>,
}

impl PickButton {
    #[must_use]
    pub fn new(label: impl Into<String>, kind: PickKind, request: PickRequest) -> Self {
        Self {
            button: Button::new(label),
            kind,
            request,
            picked: None,
        }
    }

    /// Draws the button; on a click, asks the picker and returns the path the user chose.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> Option<PathBuf> {
        let enabled = self.button.enabled;
        self.button.enabled = enabled && ui.has_picker();
        let clicked = self.button.show(ui, rect);
        self.button.enabled = enabled;
        if !clicked {
            return None;
        }
        let picked = ui.pick(self.kind, &self.request)?;
        self.picked = Some(picked.clone());
        Some(picked)
    }
}
