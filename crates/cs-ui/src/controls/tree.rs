//! Tree rows and expansion (UIS-039).

use cs_formats::layout::{ButtonMode, Font, HorizontalAlign, NodeKind, Rect, Text, VerticalAlign};

use crate::{
    NodeId,
    input::CursorPosition,
    placement::{contains, translate},
    text::TextMetrics,
    tree::{UiNode, UiTree},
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
    /// List placement a window sets at run time (HLP-014, Q-2086); without it rows indent and step as UIS-039.
    pub lists: Option<ListMetrics>,
}

/// Run-time list placement of a tree whose rows are template copies (HLP-014, Q-2086). With it:
/// - each row is `metrics.min_pitch` or its button's height, whichever is larger, or its text item's height
///   when larger still, plus 3 px tall, and a child list starts that far below its heading;
/// - a child list starts `indent` px right of its heading;
/// - a row's text starts at its button's right + `metrics.button_gap` when any row of its own list has
///   children (a row without a button keeps that space), else at its left + `item_gap`;
/// - the row after an expanded one starts `line_gap` px below the text item of the last row shown under it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ListMetrics {
    /// Pixels from a heading's left to its child list's left.
    pub indent: i32,
    /// Pixels from a row's left to its text when no row of its list has children.
    pub item_gap: i32,
    /// Pixels from the text item of the last row shown under an expanded row to the next row.
    pub line_gap: i32,
}

/// Run-time row metrics of a tree (NQP-048, Q-1807).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RowMetrics {
    /// Each row steps by at least this authored height + the item gap (3 px), as if every row carried a button
    /// this tall.
    pub min_pitch: i32,
    /// Pixels between a row's button and its text.
    pub button_gap: i32,
    /// Pixels from the tree's left to its root rows' left: the item gap, 3 px under Q-1807's rule (Q-2190). Child
    /// rows keep their indent from their heading, so they move with it.
    pub item_gap: i32,
    /// Whether a row's single-line text label draws by its own alignment in its rectangle, which starts at the
    /// row's text start and top (UIS-033, Q-2190); otherwise the text draws at that top-left.
    pub aligned_text: bool,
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
    /// The text item's top-left: where the row's text label is placed.
    pub text: [i32; 2],
    /// Where the text draws: the text item's top-left moved by the label's alignment (Q-2190).
    pub glyphs: [i32; 2],
    /// The row's own button and where it is drawn.
    pub button: Option<(NodeId, Rect)>,
    /// The trailing button and where it is drawn.
    pub trailing: Option<(NodeId, Rect)>,
    /// The text's colour: its label's, or UIS-039's selected colour.
    pub colour: u32,
}

pub(super) struct Row {
    pub id: NodeId,
    pub button: Option<NodeId>,
    pub expandable: bool,
    pub button_offset: [i32; 2],
    pub trailing: Option<NodeId>,
    pub trailing_offset: [i32; 2],
    pub hit: Rect,
    /// The text item's top-left.
    pub item: [i32; 2],
    /// Where the text draws.
    pub origin: [f32; 2],
    pub advance: f32,
    pub styled: StyledText,
    pub lines: Vec<Line>,
    pub shadow: bool,
    pub colour: u32,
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
    let lists = state.lists;
    let indent = lists.map_or(20, |lists| lists.indent);
    // HLP-014 (Q-2086): the depth and the next row's top below the last row's text item, for the row after an
    // expanded one.
    let mut last: Option<(i32, i32)> = None;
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
        if lists.is_some()
            && let Some((last_depth, after)) = last
            && depth < last_depth
        {
            y = after;
        }
        if y >= b.saturating_add(3) {
            break;
        }
        let Some(node) = tree.node(id).filter(|node| !node.hidden) else {
            continue;
        };
        let ControlState::TreeNode(state) = &node.control else {
            continue;
        };
        let child_nodes = child_rows(tree, node);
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
        let button = row_button(tree, node, state.expanded, expandable, trailing);
        let x = l
            .saturating_add(row_metrics.item_gap)
            .saturating_add(depth.saturating_mul(indent));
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
        if let Some(lists) = lists {
            text_x = match node.parent().and_then(|parent| list_button_width(tree, parent)) {
                Some(width) => x.saturating_add(width).saturating_add(row_metrics.button_gap),
                None => x.saturating_add(lists.item_gap),
            };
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
        let item = [text_x.min(r), y];
        let [dx, dy] = match label {
            Some((node, label)) if row_metrics.aligned_text && label.single_line => {
                aligned_offset(node.rect, label, lines.first(), cell)
            }
            _ => [0.0; 2],
        };
        let height = (lines.len() as f32 * advance).ceil() as i32;
        let bottom = if let Some(lists) = lists {
            // The text item's height: its label's rectangle, else one line.
            let text = label
                .map(|(node, _)| node.rect[3].saturating_sub(node.rect[1]))
                .filter(|&height| height > 0)
                .unwrap_or(cell.ceil() as i32);
            last = Some((depth, y.saturating_add(text).saturating_add(lists.line_gap)));
            y.saturating_add(text.max(button_height).max(min_pitch).saturating_add(3))
        } else {
            y.saturating_add(
                height
                    .max(button_height.saturating_add(3))
                    .max(min_pitch.saturating_add(3)),
            )
        };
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
                item,
                origin: [item[0] as f32 + dx, item[1] as f32 + dy],
                advance,
                styled,
                lines,
                shadow: spec.shadow,
                colour: spec.colour,
            });
        }
        y = bottom;
    }
    rows
}

/// Where a single-line label's text draws from its item's top-left, by its alignment in its rectangle's size as a
/// text control places it (UIS-033, Q-2190): a line wider than the rectangle draws left-aligned. A zero-sized
/// rectangle leaves that axis at the item's edge.
fn aligned_offset(rect: Rect, label: &Text, line: Option<&Line>, cell: f32) -> [f32; 2] {
    let [l, t, r, b] = rect.map(|axis| axis as f32);
    let (width, height) = (r - l, b - t);
    let dx = match line {
        Some(line) if width > 0.0 && line.width() <= width => match label.align {
            HorizontalAlign::Left => 0.0,
            HorizontalAlign::Centre => ((width - line.width()) / 2.0).floor(),
            HorizontalAlign::Right => width - line.width(),
        },
        _ => 0.0,
    };
    let dy = if height > 0.0 {
        match label.valign {
            VerticalAlign::Top => 0.0,
            VerticalAlign::Middle => ((height - cell) / 2.0).floor(),
            VerticalAlign::Bottom => height - cell,
        }
    } else {
        0.0
    };
    [dx, dy]
}

/// A row's visible child rows.
fn child_rows(tree: &UiTree, node: &UiNode) -> Vec<NodeId> {
    node.children()
        .iter()
        .copied()
        .filter(|&id| {
            tree.node(id)
                .is_some_and(|child| !child.hidden && matches!(child.kind, NodeKind::TreeNode))
        })
        .collect()
}

/// A row's own button: for a row with children the visible one whose role is its expanded state, else a visible
/// toggle.
fn row_button(
    tree: &UiTree,
    node: &UiNode,
    expanded: bool,
    expandable: bool,
    trailing: Option<NodeId>,
) -> Option<NodeId> {
    node.children().iter().copied().find(|&id| {
        Some(id) != trailing
            && tree.node(id).is_some_and(|child| {
                !child.hidden
                    && matches!(child.kind, NodeKind::Button { mode, .. } if
                        if expandable { child.role == u32::from(expanded) } else { mode == ButtonMode::Toggle })
            })
    })
}

/// The button width of the first row with children in `parent`'s list (HLP-014, Q-2086).
fn list_button_width(tree: &UiTree, parent: NodeId) -> Option<i32> {
    tree.node(parent)?.children().iter().find_map(|&id| {
        let node = tree.node(id).filter(|node| !node.hidden)?;
        let ControlState::TreeNode(state) = &node.control else {
            return None;
        };
        if child_rows(tree, node).is_empty() {
            return None;
        }
        let trailing = state.trailing;
        let [left, _, right, _] = tree
            .node(row_button(tree, node, state.expanded, true, trailing)?)?
            .rect;
        Some(right.saturating_sub(left))
    })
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
            text: self.item,
            glyphs: [self.origin[0] as i32, self.origin[1] as i32],
            button: place(self.button, self.button_offset),
            trailing: place(self.trailing, self.trailing_offset),
            colour: self.colour,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{placement::UiScale, text::TextMeasurement};

    /// Every character 7 px wide in a 13-px cell, shorter than the 19-px text items below.
    struct Cell13;

    impl TextMetrics for Cell13 {
        fn measure(&mut self, _: &Font, _: f32, text: &str) -> TextMeasurement {
            TextMeasurement {
                width: 7.0 * text.chars().count() as f32,
                line_height: 13.0,
                ..Default::default()
            }
        }
    }

    /// A tree at (10, 20) holding root row `a` (a heading over `child`) and root row `b`, each row's text a label
    /// `text` of `size` with `align`/`valign`, and the heading's 23-px button pair.
    fn tree(align: &str, valign: &str, size: [i32; 2]) -> UiTree {
        let [w, h] = size;
        let label = |path: &str| {
            format!(
                "[[{path}]]\nkind='text'\nid='text'\nfont={{role='ui',size=10}}\nsingle_line=true\n\
                 align='{align}'\nvalign='{valign}'\nrect=[0,0,{w},{h}]\n"
            )
        };
        let mut source = String::from(
            "format=1\ndesign_size=[800,600]\n[root]\nkind='window'\nrect=[0,0,400,300]\n\
             [[root.children]]\nkind='tree'\nid='tree'\nrect=[10,20,300,200]\n\
             [[root.children.children]]\nkind='tree_node'\nid='a'\nrect=[0,0,0,0]\n",
        );
        source.push_str(&label("root.children.children.children"));
        for (role, id) in ["plus", "minus"].into_iter().enumerate() {
            source.push_str(&format!(
                "[[root.children.children.children]]\nkind='button'\nid='{id}'\nrole={role}\nrect=[0,0,17,23]\n"
            ));
        }
        source
            .push_str("[[root.children.children.children]]\nkind='tree_node'\nid='child'\nrect=[0,0,0,0]\n");
        source.push_str(&label("root.children.children.children.children"));
        source.push_str("[[root.children.children]]\nkind='tree_node'\nid='b'\nrect=[0,0,0,0]\n");
        source.push_str(&label("root.children.children.children"));
        let layout = cs_formats::layout::read(source.as_bytes()).unwrap();
        let mut tree = UiTree::new(&layout.root, UiScale::default());
        for (path, text) in [
            ["tree", "a", "text"].as_slice(),
            &["tree", "a", "child", "text"],
            &["tree", "b", "text"],
        ]
        .into_iter()
        .zip(["Head", "Leaf", "Next"])
        {
            let id = tree.find(path.to_vec()).unwrap();
            tree.node_mut(id).unwrap().text = Some(text.into());
        }
        let a = tree.find(["tree", "a"]).unwrap();
        if let ControlState::TreeNode(state) = &mut tree.node_mut(a).unwrap().control {
            state.expanded = true;
        }
        tree
    }

    /// Lays out the tree with Q-1807's rule (`q1807`) or UIS-039's plain rows.
    fn laid(tree: &mut UiTree, q1807: bool) -> Vec<TreeRow> {
        let id = tree.find(["tree"]).unwrap();
        if let ControlState::Tree(state) = &mut tree.node_mut(id).unwrap().control
            && q1807
        {
            state.metrics = RowMetrics {
                min_pitch: 23,
                button_gap: 3,
                item_gap: 3,
                aligned_text: true,
            };
        }
        let mut strings = |_: &cs_formats::strings::StringId| None::<String>;
        rows(tree, id, &mut Cell13, &mut strings)
            .iter()
            .map(|row| row.placed(tree))
            .collect()
    }

    /// Q-2190 (HLP-014, NQP-048): under Q-1807's rule the first row's top-left is the tree's top-left + (3, 0), its
    /// button with it; child rows keep their indent from their heading. UIS-039's plain rows keep the tree's left.
    #[test]
    fn q2190_root_rows_start_the_item_gap_right_of_the_tree() {
        let mut plain = tree("left", "top", [150, 19]);
        let plain = laid(&mut plain, false);
        let mut q1807 = tree("left", "top", [150, 19]);
        let q1807 = laid(&mut q1807, true);
        let lefts = |rows: &[TreeRow]| rows.iter().map(|row| row.hit[0]).collect::<Vec<_>>();
        assert_eq!(lefts(&plain), [10, 30, 10]);
        assert_eq!(lefts(&q1807), [13, 33, 13]);
        assert_eq!(q1807[0].hit[1], 20, "no inset down");
        assert_eq!(q1807[0].button.map(|(_, rect)| rect), Some([13, 20, 30, 43]));
        // Text 3 px right of the heading's button; the rows without one start at their left.
        let texts: Vec<_> = q1807.iter().map(|row| row.text).collect();
        assert_eq!(texts, [[33, 20], [33, 46], [13, 72]]);
    }

    /// Q-2190 (HLP-014, NQP-048, UIS-033): under Q-1807's rule a row's single-line label draws by its own alignment
    /// in its 19-px rectangle placed at the row's text start and top: middle-aligned 13-px text draws 3 px down.
    /// The text item, button and hit rectangle stay at the row's top.
    #[test]
    fn q2190_row_text_draws_by_its_alignment_in_its_rectangle() {
        let mut middle = tree("left", "middle", [150, 19]);
        let rows = laid(&mut middle, true);
        for row in &rows {
            assert_eq!(row.glyphs, [row.text[0], row.text[1] + 3], "{row:?}");
            assert_eq!(row.text[1], row.hit[1]);
        }
        assert_eq!(rows[0].button.map(|(_, rect)| rect[1]), Some(rows[0].text[1]));
        // Bottom, and the horizontal alignments of a line narrower than the item ("Head" is 28 px).
        for (align, valign, offset) in [
            ("left", "top", [0, 0]),
            ("left", "bottom", [0, 6]),
            ("centre", "middle", [61, 3]),
            ("right", "top", [122, 0]),
        ] {
            let mut tree = tree(align, valign, [150, 19]);
            let row = &laid(&mut tree, true)[0];
            assert_eq!(
                row.glyphs,
                [row.text[0] + offset[0], row.text[1] + offset[1]],
                "{align} {valign}"
            );
        }
        // A line wider than its item draws left-aligned (UIS-033).
        let mut narrow = tree("right", "middle", [20, 19]);
        let row = &laid(&mut narrow, true)[0];
        assert_eq!(row.glyphs, [row.text[0], row.text[1] + 3]);
        // UIS-039's plain rows draw the text at the row's top-left.
        let mut plain = tree("left", "middle", [150, 19]);
        for row in laid(&mut plain, false) {
            assert_eq!(row.glyphs, row.text);
        }
    }
}
