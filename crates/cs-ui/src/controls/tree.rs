//! Tree rows and expansion (UIS-039).

use cs_formats::layout::{ButtonMode, Font, NodeKind, Rect, Text};

use crate::{
    NodeId,
    input::CursorPosition,
    placement::{contains, translate},
    text::TextMetrics,
    tree::UiTree,
};

use super::{
    ControlState, StringLookup, resolve,
    text::{Line, StyledText},
};

#[derive(Debug, Default)]
pub struct Tree {
    pub selected: Option<NodeId>,
    /// Vertical scroll in physical pixels.
    pub scroll: i32,
    pub(super) active_button: Option<(NodeId, NodeId)>,
    /// Row metrics a window sets at run time; the default keeps UIS-039's plain rows.
    pub metrics: RowMetrics,
}

/// Run-time row metrics of a tree (NQP-048, Q-1807).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RowMetrics {
    /// Each row steps by at least this authored height + the item gap (3 px), as if every row carried a button
    /// this tall.
    pub min_pitch: i32,
    /// Pixels between a row's button and its text.
    pub button_gap: i32,
}

#[derive(Debug, Default)]
pub struct TreeNode {
    pub expanded: bool,
    /// A button child drawn and hit at its rectangle relative to the row's text, rather than as the row's own
    /// button before the text (NQP-048's track box). It does not move the text or expand the node.
    pub trailing: Option<NodeId>,
}

/// A laid-out tree row in placed pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub node: NodeId,
    /// The row's click rectangle.
    pub hit: Rect,
    /// The text's top-left.
    pub text: [i32; 2],
    /// The row's own button and where it is drawn.
    pub button: Option<(NodeId, Rect)>,
    /// The trailing button and where it is drawn.
    pub trailing: Option<(NodeId, Rect)>,
}

pub(super) struct Row {
    pub id: NodeId,
    pub button: Option<NodeId>,
    pub expandable: bool,
    pub button_offset: [i32; 2],
    pub trailing: Option<NodeId>,
    pub trailing_offset: [i32; 2],
    pub hit: Rect,
    pub origin: [f32; 2],
    pub advance: f32,
    pub styled: StyledText,
    pub lines: Vec<Line>,
    pub shadow: bool,
}

pub(super) fn clip([l, t, r, b]: Rect) -> Rect {
    [l, t.saturating_sub(3), r, b.saturating_add(3)]
}

pub(super) fn rows(
    tree: &UiTree,
    id: NodeId,
    metrics: &mut impl TextMetrics,
    strings: &mut StringLookup,
) -> Vec<Row> {
    let Some(root) = tree.node(id) else {
        return Vec::new();
    };
    let ControlState::Tree(state) = &root.control else {
        return Vec::new();
    };
    let [l, t, r, b] = root.rect;
    let selected = state.selected;
    let row_metrics = state.metrics;
    let min_pitch = tree.scale().pixels(row_metrics.min_pitch);
    let mut rows = Vec::new();
    let mut y = t.saturating_sub(state.scroll.max(0));
    let mut pending: Vec<_> = root
        .children()
        .iter()
        .rev()
        .copied()
        .map(|id| (id, 0_i32))
        .collect();
    while let Some((id, depth)) = pending.pop() {
        if y >= b.saturating_add(3) {
            break;
        }
        let Some(node) = tree.node(id).filter(|node| !node.hidden) else {
            continue;
        };
        let ControlState::TreeNode(state) = &node.control else {
            continue;
        };
        let child_nodes: Vec<_> = node
            .children()
            .iter()
            .copied()
            .filter(|&id| {
                tree.node(id)
                    .is_some_and(|child| !child.hidden && matches!(child.kind, NodeKind::TreeNode))
            })
            .collect();
        let label = node
            .children()
            .iter()
            .filter_map(|&id| tree.node(id))
            .find_map(|child| {
                if let NodeKind::Text(spec) = &child.kind
                    && !child.hidden
                {
                    Some((child, spec))
                } else {
                    None
                }
            });
        let mut spec = label.map(|(_, spec)| spec.clone()).unwrap_or_else(|| Text {
            font: Font {
                role: "ui".to_owned(),
                size: 10.0,
                bold: false,
                italic: false,
            },
            colour: 0xffff_ffff,
            text: None,
            line_spacing: 0,
            single_line: true,
            align: Default::default(),
            valign: Default::default(),
            shadow: false,
        });
        if state.expanded {
            pending.extend(child_nodes.iter().rev().map(|&child| (child, depth + 1)));
        }
        if selected == Some(id) {
            spec.colour = 0xff77_77ff;
        }
        let expandable = !child_nodes.is_empty();
        let trailing = state.trailing.filter(|&id| {
            node.children().contains(&id)
                && tree
                    .node(id)
                    .is_some_and(|child| !child.hidden && matches!(child.kind, NodeKind::Button { .. }))
        });
        let button = node.children().iter().copied().find(|&id| {
            Some(id) != trailing
                && tree.node(id).is_some_and(|child| {
                !child.hidden && matches!(child.kind, NodeKind::Button { mode, .. } if
                    if expandable { child.role == u32::from(state.expanded) } else { mode == ButtonMode::Toggle })
            })
        });
        let x = l.saturating_add(depth.saturating_mul(20));
        let mut text_x = x;
        let mut button_height = 0;
        let mut button_offset = [0, 0];
        if let Some(button) = button.and_then(|id| tree.node(id)) {
            let [left, top, right, bottom] = button.rect;
            text_x = x
                .saturating_add(right.saturating_sub(left))
                .saturating_add(row_metrics.button_gap);
            button_height = bottom.saturating_sub(top);
            button_offset = [x.saturating_sub(left), y.saturating_sub(top)];
        }
        let value = node
            .text
            .clone()
            .or_else(|| label.and_then(|(node, _)| node.text.clone()))
            .or_else(|| spec.text.as_ref().and_then(|value| resolve(value, strings)))
            .unwrap_or_default();
        let factor = tree.scale().factor() as f32;
        let cell = metrics.measure(&spec.font, factor, "").line_height;
        let styled = StyledText::new(&value, None, &spec.font, spec.colour, factor);
        let lines = styled.lines(metrics, r.saturating_sub(text_x).max(0) as f32, false);
        let advance = (cell + 3.0).max(1.0);
        let height = (lines.len() as f32 * advance).ceil() as i32;
        let bottom = y.saturating_add(
            height
                .max(button_height.saturating_add(3))
                .max(min_pitch.saturating_add(3)),
        );
        let [node_left, node_top, _, _] = node.rect;
        let trailing_offset = [text_x.saturating_sub(node_left), y.saturating_sub(node_top)];
        if bottom > t.saturating_sub(3) {
            rows.push(Row {
                id,
                button,
                expandable,
                button_offset,
                trailing,
                trailing_offset,
                hit: [x, y, r, bottom.saturating_sub(3)],
                origin: [text_x.min(r) as f32, y as f32],
                advance,
                styled,
                lines,
                shadow: spec.shadow,
            });
        }
        y = bottom;
    }
    rows
}

impl Row {
    /// The row's buttons with their draw offsets: its own button, then the trailing one.
    pub fn buttons(&self) -> impl Iterator<Item = (NodeId, [i32; 2])> {
        [
            self.button.map(|id| (id, self.button_offset)),
            self.trailing.map(|id| (id, self.trailing_offset)),
        ]
        .into_iter()
        .flatten()
    }

    pub fn button_at(&self, tree: &UiTree, point: CursorPosition) -> Option<NodeId> {
        self.buttons().find_map(|(id, offset)| {
            let node = tree.node(id)?;
            contains(translate(node.hit.unwrap_or(node.rect), offset), point).then_some(id)
        })
    }

    pub fn placed(&self, tree: &UiTree) -> TreeRow {
        let place = |button: Option<NodeId>, offset| {
            button.and_then(|id| Some((id, translate(tree.node(id)?.rect, offset))))
        };
        TreeRow {
            node: self.id,
            hit: self.hit,
            text: [self.origin[0] as i32, self.origin[1] as i32],
            button: place(self.button, self.button_offset),
            trailing: place(self.trailing, self.trailing_offset),
        }
    }
}
