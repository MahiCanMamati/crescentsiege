//! Generic widgets drawn with the UI system (ENG-162). Each widget keeps its own state; its `show`
//! method handles this frame's input inside a rectangle, draws, and says what changed.

mod button;
mod check_box;
mod list;
mod progress;
mod scroll;
mod status;
mod table;
mod tabs;
mod text_field;
mod tree;

#[cfg(test)]
pub(crate) mod testing;

pub use button::Button;
pub use check_box::CheckBox;
pub use list::{List, ListResponse};
pub use progress::ProgressBar;
pub use scroll::Scroll;
pub use status::{StatusLevel, StatusLine};
pub use table::{Column, RowSource, SortOrder, Table, TableResponse, VecRows};
pub use tabs::{Tabs, TabsResponse};
pub use text_field::{TextField, TextFieldResponse};
pub use tree::{Tree, TreeNode, TreeResponse};

use crate::{geom::Rect, ui::Ui};

/// Click tracking shared by buttons, check boxes and rows: a click is a press and a release both
/// over the same rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Press {
    down: bool,
}

impl Press {
    /// Returns whether this frame completes a click on `rect`.
    pub(crate) fn update(&mut self, ui: &Ui<'_>, rect: Rect, enabled: bool) -> bool {
        let input = ui.input();
        if !enabled {
            self.down = false;
            return false;
        }
        if ui.pressed(rect) {
            self.down = true;
        }
        if input.left.release {
            let clicked = self.down && ui.hovered(rect);
            self.down = false;
            return clicked;
        }
        if !input.left.held {
            self.down = false;
        }
        false
    }

    pub(crate) fn is_down(self) -> bool {
        self.down
    }
}
