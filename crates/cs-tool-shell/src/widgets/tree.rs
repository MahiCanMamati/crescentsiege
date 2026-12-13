//! A tree of labelled nodes that expand and collapse.

use crate::{geom::Rect, paint::Align, ui::Ui};

use super::Scroll;

/// One node of a tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeNode {
    pub label: String,
    pub children: Vec<TreeNode>,
    pub expanded: bool,
}

impl TreeNode {
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_children(mut self, children: Vec<TreeNode>) -> Self {
        self.children = children;
        self
    }
}

/// What a tree did this frame. Nodes are named by their path: child indices from the roots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TreeResponse {
    /// The newly selected node, when a click changed the selection.
    pub selected: Option<Vec<usize>>,
    /// A node expanded (true) or collapsed (false).
    pub toggled: Option<(Vec<usize>, bool)>,
    /// A node double-clicked.
    pub activated: Option<Vec<usize>>,
}

/// A scrolling tree view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tree {
    pub roots: Vec<TreeNode>,
    /// The selected node's path.
    pub selected: Option<Vec<usize>>,
    pub scroll: Scroll,
}

struct Row {
    path: Vec<usize>,
    depth: usize,
    parent: bool,
    expanded: bool,
}

impl Tree {
    #[must_use]
    pub fn new(roots: Vec<TreeNode>) -> Self {
        Self {
            roots,
            ..Self::default()
        }
    }

    /// The node at a path.
    #[must_use]
    pub fn node(&self, path: &[usize]) -> Option<&TreeNode> {
        let (first, rest) = path.split_first()?;
        rest.iter()
            .try_fold(self.roots.get(*first)?, |node, index| node.children.get(*index))
    }

    /// The node at a path, to change.
    pub fn node_mut(&mut self, path: &[usize]) -> Option<&mut TreeNode> {
        let (first, rest) = path.split_first()?;
        rest.iter().try_fold(self.roots.get_mut(*first)?, |node, index| {
            node.children.get_mut(*index)
        })
    }

    /// The paths of the rows shown: every root, and the children of expanded nodes.
    #[must_use]
    pub fn visible_paths(&self) -> Vec<Vec<usize>> {
        self.rows().into_iter().map(|row| row.path).collect()
    }

    fn rows(&self) -> Vec<Row> {
        fn walk(nodes: &[TreeNode], path: &mut Vec<usize>, rows: &mut Vec<Row>) {
            for (index, node) in nodes.iter().enumerate() {
                path.push(index);
                rows.push(Row {
                    path: path.clone(),
                    depth: path.len() - 1,
                    parent: !node.children.is_empty(),
                    expanded: node.expanded,
                });
                if node.expanded {
                    walk(&node.children, path, rows);
                }
                path.pop();
            }
        }
        let mut rows = Vec::new();
        walk(&self.roots, &mut Vec::new(), &mut rows);
        rows
    }

    /// Draws the tree. A click on a node's arrow expands or collapses it; a click on its label
    /// selects it; a double click activates it and toggles a parent.
    pub fn show(&mut self, ui: &mut Ui<'_>, rect: Rect) -> TreeResponse {
        let theme = ui.theme().clone();
        let colours = theme.colours;
        let row_h = ui.px(theme.metrics.row_height);
        let indent = ui.px(theme.metrics.indent);
        let (area, track) = rect.split_right(ui.px(theme.metrics.scrollbar));
        let rows = self.rows();
        self.scroll
            .show(ui, area, track, rows.len() as f32 * row_h, row_h);
        let mut response = TreeResponse::default();
        let input = ui.input().clone();
        if input.left.press
            && ui.hovered(area)
            && let Some([x, y]) = ui.pointer()
        {
            let index = ((y - area.y + self.scroll.offset) / row_h).floor();
            if let Some(row) = (index >= 0.0).then(|| rows.get(index as usize)).flatten() {
                let arrow_left = area.x + row.depth as f32 * indent;
                let on_arrow = row.parent && x >= arrow_left && x < arrow_left + indent;
                if on_arrow || (input.left.double && row.parent) {
                    let expanded = !row.expanded;
                    if let Some(node) = self.node_mut(&row.path) {
                        node.expanded = expanded;
                    }
                    response.toggled = Some((row.path.clone(), expanded));
                }
                if !on_arrow {
                    if self.selected.as_ref() != Some(&row.path) {
                        self.selected = Some(row.path.clone());
                        response.selected = Some(row.path.clone());
                    }
                    if input.left.double {
                        response.activated = Some(row.path.clone());
                    }
                }
            }
        }
        let rows = if response.toggled.is_some() {
            self.rows()
        } else {
            rows
        };
        let painter = ui.painter();
        painter.fill(area, colours.panel);
        painter.push_clip(area);
        let first = (self.scroll.offset / row_h).floor().max(0.0) as usize;
        let shown = (area.h / row_h).ceil() as usize + 1;
        for (index, row) in rows.iter().enumerate().skip(first).take(shown) {
            let y = area.y + index as f32 * row_h - self.scroll.offset;
            let line = Rect::new(area.x, y, area.w, row_h);
            if self.selected.as_ref() == Some(&row.path) {
                painter.fill(line, colours.selection);
            }
            let arrow_left = area.x + row.depth as f32 * indent;
            if row.parent {
                let size = (indent / 4.0).round();
                let [cx, cy] = [arrow_left + indent / 2.0, y + row_h / 2.0];
                let points = if row.expanded {
                    [
                        [cx - size, cy - size / 2.0],
                        [cx + size, cy - size / 2.0],
                        [cx, cy + size / 2.0],
                    ]
                } else {
                    [
                        [cx - size / 2.0, cy - size],
                        [cx - size / 2.0, cy + size],
                        [cx + size / 2.0, cy],
                    ]
                };
                painter.triangle(points, colours.text_dim);
            }
            let label = Rect::new(arrow_left + indent, y, line.right() - arrow_left - indent, row_h);
            let text = self
                .node(&row.path)
                .map(|node| node.label.as_str())
                .unwrap_or_default();
            painter.text(label, text, colours.text, Align::Left);
        }
        painter.pop_clip();
        response
    }
}

#[cfg(test)]
mod tests {
    use super::{Tree, TreeNode};
    use crate::{
        geom::Rect,
        widgets::testing::{Harness, double_at, press_at, release_at},
    };

    fn tree() -> Tree {
        Tree::new(vec![
            TreeNode::new("Assets").with_children(vec![
                TreeNode::new("Models"),
                TreeNode::new("Textures").with_children(vec![TreeNode::new("Ground")]),
            ]),
            TreeNode::new("Scenes"),
        ])
    }

    #[test]
    fn eng_162_tree_expands_on_the_arrow_and_selects_on_the_label() {
        let mut harness = Harness::new();
        let mut tree = tree();
        let rect = Rect::new(0.0, 0.0, 300.0, 200.0);
        assert_eq!(tree.visible_paths(), [vec![0], vec![1]]);
        // The arrow of row 0 is x 0 to 16.
        let (response, _) = harness.frame(press_at(8.0, 10.0), |ui| tree.show(ui, rect));
        assert_eq!(response.toggled, Some((vec![0], true)));
        assert_eq!(response.selected, None);
        assert_eq!(tree.visible_paths(), [vec![0], vec![0, 0], vec![0, 1], vec![1]]);
        harness.frame(release_at(8.0, 10.0), |ui| tree.show(ui, rect));
        // Row 2 is "Textures" at depth 1: its arrow is x 16 to 32; its label starts at 32.
        let (response, _) = harness.frame(press_at(60.0, 50.0), |ui| tree.show(ui, rect));
        assert_eq!(response.selected, Some(vec![0, 1]));
        assert_eq!(response.toggled, None);
        assert_eq!(tree.selected, Some(vec![0, 1]));
        harness.frame(release_at(60.0, 50.0), |ui| tree.show(ui, rect));
        // A double click on the label activates it and expands it.
        let (response, _) = harness.frame(double_at(60.0, 50.0), |ui| tree.show(ui, rect));
        assert_eq!(response.activated, Some(vec![0, 1]));
        assert_eq!(response.toggled, Some((vec![0, 1], true)));
        assert_eq!(
            tree.node(&[0, 1, 0]).map(|node| node.label.as_str()),
            Some("Ground")
        );
        assert_eq!(tree.visible_paths().len(), 5);
        harness.frame(release_at(60.0, 50.0), |ui| tree.show(ui, rect));
        // A leaf has no arrow: a click there selects it.
        let (response, _) = harness.frame(press_at(20.0, 30.0), |ui| tree.show(ui, rect));
        assert_eq!(response.toggled, None);
        assert_eq!(response.selected, Some(vec![0, 0]));
        harness.frame(release_at(20.0, 30.0), |ui| tree.show(ui, rect));
        // Collapsing the root hides its rows.
        let (response, _) = harness.frame(press_at(8.0, 10.0), |ui| tree.show(ui, rect));
        assert_eq!(response.toggled, Some((vec![0], false)));
        assert_eq!(tree.visible_paths(), [vec![0], vec![1]]);
    }
}
