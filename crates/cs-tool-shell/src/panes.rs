//! Panes: a window split horizontally or vertically, nested to any depth, with dividers the user
//! drags to resize (ENG-162).

use cs_platform::window::CursorShape;

use crate::{geom::Rect, ui::Ui};

/// A host-chosen pane identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u32);

/// How a split arranges its two children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Side by side, with a vertical divider between them.
    Horizontal,
    /// One above the other, with a horizontal divider between them.
    Vertical,
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Leaf(PaneId),
    Split {
        axis: Axis,
        /// The first child's share of the space left after the divider, 0 to 1.
        ratio: f32,
        first: usize,
        second: usize,
    },
}

/// A divider of a laid-out tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Divider {
    /// The split node it belongs to.
    pub split: usize,
    pub axis: Axis,
    /// The divider's own rectangle (the part the user grabs).
    pub rect: Rect,
    /// The whole rectangle of the split, both children and the divider.
    pub span: Rect,
}

/// Pane and divider rectangles for one window size.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PaneLayout {
    pub panes: Vec<(PaneId, Rect)>,
    pub dividers: Vec<Divider>,
}

impl PaneLayout {
    /// The rectangle of one pane.
    #[must_use]
    pub fn pane(&self, id: PaneId) -> Option<Rect> {
        self.panes
            .iter()
            .find_map(|&(pane, rect)| (pane == id).then_some(rect))
    }
}

/// A tree of splits with panes at its leaves.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneTree {
    nodes: Vec<Node>,
    root: usize,
    drag: Option<usize>,
}

impl PaneTree {
    /// A tree with one pane filling the window.
    #[must_use]
    pub fn new(root: PaneId) -> Self {
        Self {
            nodes: vec![Node::Leaf(root)],
            root: 0,
            drag: None,
        }
    }

    /// Splits `pane` in two: `pane` keeps the first part (left or top) and `new` takes the
    /// second. `ratio` is the first part's share. False if `pane` is not in the tree or `new` is.
    pub fn split(&mut self, pane: PaneId, axis: Axis, ratio: f32, new: PaneId) -> bool {
        if self.leaf(new).is_some() {
            return false;
        }
        let Some(index) = self.leaf(pane) else {
            return false;
        };
        let first = self.nodes.len();
        self.nodes.push(Node::Leaf(pane));
        self.nodes.push(Node::Leaf(new));
        if let Some(node) = self.nodes.get_mut(index) {
            *node = Node::Split {
                axis,
                ratio: clean_ratio(ratio),
                first,
                second: first + 1,
            };
        }
        true
    }

    /// The ratio of the split that directly holds `pane`.
    #[must_use]
    pub fn ratio_of(&self, pane: PaneId) -> Option<f32> {
        let leaf = self.leaf(pane)?;
        self.nodes.iter().find_map(|node| match *node {
            Node::Split {
                ratio, first, second, ..
            } if first == leaf || second == leaf => Some(ratio),
            _ => None,
        })
    }

    /// Whether a divider is being dragged.
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn leaf(&self, pane: PaneId) -> Option<usize> {
        self.nodes.iter().position(|node| *node == Node::Leaf(pane))
    }

    /// Lays out the tree in `rect` with dividers `divider` pixels thick.
    #[must_use]
    pub fn layout(&self, rect: Rect, divider: f32) -> PaneLayout {
        let mut layout = PaneLayout::default();
        self.layout_node(self.root, rect, divider, &mut layout, 0);
        layout
    }

    fn layout_node(&self, index: usize, rect: Rect, divider: f32, layout: &mut PaneLayout, depth: usize) {
        // A tree built through `split` has no cycles; the depth bound guards a corrupt one.
        if depth > self.nodes.len() {
            return;
        }
        match self.nodes.get(index) {
            Some(&Node::Leaf(pane)) => layout.panes.push((pane, rect)),
            Some(&Node::Split {
                axis,
                ratio,
                first,
                second,
            }) => {
                let (a, bar, b) = split_rect(rect, axis, ratio, divider);
                layout.dividers.push(Divider {
                    split: index,
                    axis,
                    rect: bar,
                    span: rect,
                });
                self.layout_node(first, a, divider, layout, depth + 1);
                self.layout_node(second, b, divider, layout, depth + 1);
            }
            None => {}
        }
    }

    /// Moves a divider by pointer input: a press on a divider starts a drag, holding the button
    /// moves it (each side keeps at least `min` pixels where there is room), release ends it.
    /// Returns whether a ratio changed.
    pub fn drag(
        &mut self,
        layout: &PaneLayout,
        pointer: Option<[f32; 2]>,
        press: bool,
        held: bool,
        min: f32,
    ) -> bool {
        if press {
            self.drag = pointer.and_then(|point| {
                layout
                    .dividers
                    .iter()
                    .find(|divider| divider.rect.contains(point))
                    .map(|divider| divider.split)
            });
        }
        if !held {
            self.drag = None;
            return false;
        }
        let (Some(split), Some([x, y])) = (self.drag, pointer) else {
            return false;
        };
        let Some(divider) = layout.dividers.iter().find(|divider| divider.split == split) else {
            return false;
        };
        let (start, length, thickness, at) = match divider.axis {
            Axis::Horizontal => (divider.span.x, divider.span.w, divider.rect.w, x),
            Axis::Vertical => (divider.span.y, divider.span.h, divider.rect.h, y),
        };
        let free = length - thickness;
        if free <= 0.0 {
            return false;
        }
        let first = (at - start - thickness / 2.0).clamp(0.0, free);
        let first = if free >= 2.0 * min {
            first.clamp(min, free - min)
        } else {
            free / 2.0
        };
        let new_ratio = first / free;
        match self.nodes.get_mut(split) {
            Some(Node::Split { ratio, .. }) if (*ratio - new_ratio).abs() > f32::EPSILON => {
                *ratio = new_ratio;
                true
            }
            _ => false,
        }
    }

    /// Lays out the panes in `rect`, handles divider drags, draws the dividers and returns each
    /// pane's rectangle. The host draws the panes' contents.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> PaneLayout {
        let theme = ui.theme().clone();
        let thickness = ui.px(theme.metrics.divider);
        let min = ui.px(theme.metrics.min_pane);
        let layout = self.layout(rect, thickness);
        let input = ui.input().clone();
        let pointer = ui.pointer();
        let press = input.left.press && pointer.is_some_and(|point| rect.contains(point));
        if self.drag(&layout, pointer, press, input.left.held, min) {
            let layout = self.layout(rect, thickness);
            self.draw(ui, &layout);
            return layout;
        }
        self.draw(ui, &layout);
        layout
    }

    fn draw(&self, ui: &mut Ui<'_>, layout: &PaneLayout) {
        let colours = ui.theme().colours;
        for divider in &layout.dividers {
            let active = self.drag == Some(divider.split);
            let hovered = ui.hovered(divider.rect);
            if active || hovered {
                ui.set_cursor(match divider.axis {
                    Axis::Horizontal => CursorShape::ResizeHorizontal,
                    Axis::Vertical => CursorShape::ResizeVertical,
                });
            }
            let colour = if active {
                colours.divider_active
            } else {
                colours.divider
            };
            ui.painter().fill(divider.rect, colour);
        }
    }
}

fn clean_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

fn split_rect(rect: Rect, axis: Axis, ratio: f32, divider: f32) -> (Rect, Rect, Rect) {
    match axis {
        Axis::Horizontal => {
            let divider = divider.min(rect.w);
            let first = ((rect.w - divider) * ratio).round();
            let (a, rest) = rect.split_left(first);
            let (bar, b) = rest.split_left(divider);
            (a, bar, b)
        }
        Axis::Vertical => {
            let divider = divider.min(rect.h);
            let first = ((rect.h - divider) * ratio).round();
            let (a, rest) = rect.split_top(first);
            let (bar, b) = rest.split_top(divider);
            (a, bar, b)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Axis, PaneId, PaneTree};
    use crate::geom::Rect;

    const A: PaneId = PaneId(1);
    const B: PaneId = PaneId(2);
    const C: PaneId = PaneId(3);

    fn nested() -> PaneTree {
        let mut tree = PaneTree::new(A);
        assert!(tree.split(A, Axis::Horizontal, 0.5, B));
        assert!(tree.split(B, Axis::Vertical, 0.5, C));
        tree
    }

    #[test]
    fn eng_162_nested_splits_lay_out_panes_and_dividers() {
        let tree = nested();
        let layout = tree.layout(Rect::from_size(1004.0, 604.0), 4.0);
        assert_eq!(layout.pane(A), Some(Rect::new(0.0, 0.0, 500.0, 604.0)));
        assert_eq!(layout.pane(B), Some(Rect::new(504.0, 0.0, 500.0, 300.0)));
        assert_eq!(layout.pane(C), Some(Rect::new(504.0, 304.0, 500.0, 300.0)));
        assert_eq!(layout.dividers.len(), 2);
        assert_eq!(layout.dividers[0].rect, Rect::new(500.0, 0.0, 4.0, 604.0));
        assert_eq!(layout.dividers[1].rect, Rect::new(504.0, 300.0, 500.0, 4.0));
        // A pane already in the tree cannot be added again; an absent pane cannot be split.
        let mut tree = tree;
        assert!(!tree.split(A, Axis::Vertical, 0.5, C));
        assert!(!tree.split(PaneId(9), Axis::Vertical, 0.5, PaneId(10)));
    }

    #[test]
    fn eng_162_dragging_a_divider_resizes_its_split_within_the_minimum() {
        let mut tree = nested();
        let rect = Rect::from_size(1004.0, 604.0);
        let layout = tree.layout(rect, 4.0);
        // Press on the vertical divider of the root split and drag it left.
        assert!(!tree.drag(&layout, Some([502.0, 100.0]), true, true, 40.0));
        assert!(tree.dragging());
        assert!(tree.drag(&layout, Some([302.0, 100.0]), false, true, 40.0));
        let layout = tree.layout(rect, 4.0);
        assert_eq!(layout.pane(A), Some(Rect::new(0.0, 0.0, 300.0, 604.0)));
        assert_eq!(layout.pane(B).map(|rect| (rect.x, rect.w)), Some((304.0, 700.0)));
        // The nested split follows its parent, keeping its own ratio.
        assert_eq!(layout.pane(C).map(|rect| rect.y), Some(304.0));
        // Past the edge, the first side keeps the minimum.
        tree.drag(&layout, Some([0.0, 100.0]), false, true, 40.0);
        let layout = tree.layout(rect, 4.0);
        assert_eq!(layout.pane(A).map(|rect| rect.w), Some(40.0));
        // Release ends the drag; later motion changes nothing.
        assert!(!tree.drag(&layout, Some([800.0, 100.0]), false, false, 40.0));
        assert!(!tree.dragging());
        assert!(!tree.drag(&layout, Some([800.0, 100.0]), false, true, 40.0));
        // The nested divider drags on its own axis.
        assert!(!tree.drag(&layout, Some([600.0, 302.0]), true, true, 40.0));
        assert!(tree.drag(&layout, Some([600.0, 102.0]), false, true, 40.0));
        let layout = tree.layout(rect, 4.0);
        assert_eq!(layout.pane(B).map(|rect| rect.h), Some(100.0));
        assert_eq!(layout.pane(A).map(|rect| rect.w), Some(40.0));
        // A press away from every divider starts no drag.
        assert!(!tree.drag(&layout, Some([10.0, 10.0]), true, true, 40.0));
        assert!(!tree.dragging());
    }
}
