//! TST-042A's bottom bar: the task bar placed at 1024 x 768 and at the default window size.

use cs_engine::assets::Result;
use cs_formats::layout::registry::{AnchorEdge, Placement, WindowLayout};
use cs_ui::{NodeId, tree::UiTree};
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::{Live, Reading};

const TASK_BAR: &str = "task_bar";
/// The size every layout is designed for, checked besides the default window size.
pub(super) const DESIGN: [u32; 2] = [1024, 768];
/// A control at most this far past the viewport passes with a warning (Q-1964).
const PAST_EDGE_WARNING_PX: i32 = 1;

/// The task bar as laid out at one viewport size: whether its anchor is `bottom`, its root rectangle and the
/// rectangles of its visible controls.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bar {
    pub viewport: [u32; 2],
    pub bottom: bool,
    pub root: [i32; 4],
    pub controls: Vec<(String, [i32; 4])>,
}

/// What the check found at one size.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct BarReading {
    pub viewport: [u32; 2],
    pub root: [i32; 4],
    /// How far the root's left edge is from centred, when the anchor is `bottom`.
    pub centre_offset_px: Option<i32>,
    /// Controls more than 1 px past the viewport: each fails.
    pub outside: Vec<Json>,
    /// Controls 1 px past the viewport: each passes with this warning.
    pub warnings: Vec<Json>,
    pub problems: Vec<String>,
}

/// TST-042A: a `bottom`-anchored root is centred horizontally within 1 px, and no visible control lies outside the
/// viewport by more than 1 px; a control 1 px past an edge passes with a warning (Q-1964). A root wider than the
/// viewport, centred as MAP-126 places it (a 1026-wide root at x -1 on a 1024-wide viewport), may carry its
/// controls past the edges by its own overhang.
pub(super) fn judge(bar: &Bar) -> BarReading {
    let [width, height] = bar.viewport.map(|side| i32::try_from(side).unwrap_or(i32::MAX));
    let [left, _, right, _] = bar.root;
    let root_width = right - left;
    let offset = bar.bottom.then(|| left - (width - root_width).div_euclid(2));
    let mut problems = Vec::new();
    if let Some(offset) = offset.filter(|offset| offset.abs() > 1) {
        problems.push(format!(
            "the bottom-anchored task_bar root starts at x {left}, {offset} px from centred at {width} x {height}"
        ));
    }
    let centred = offset.is_none_or(|offset| offset.abs() <= 1);
    let [min_x, max_x] = if root_width > width && centred {
        [left.min(0), right.max(width)]
    } else {
        [0, width]
    };
    let mut outside = Vec::new();
    let mut warnings = Vec::new();
    for (control, rect) in &bar.controls {
        let [l, t, r, b] = *rect;
        let past = [min_x - l, r - max_x, -t, b - height]
            .into_iter()
            .max()
            .unwrap_or_default();
        if past > PAST_EDGE_WARNING_PX {
            outside.push(json!({"control": control, "rect": rect, "past_px": past}));
        } else if past > 0 {
            warnings.push(json!({
                "control": control, "rect": rect, "past_px": past,
                "warning": "task_bar control 1 px past the viewport",
            }));
        }
    }
    if !outside.is_empty() {
        problems.push(format!(
            "{} task_bar controls lie more than 1 px outside the {width} x {height} viewport",
            outside.len()
        ));
    }
    BarReading {
        viewport: bar.viewport,
        root: bar.root,
        centre_offset_px: offset,
        outside,
        warnings,
        problems,
    }
}

fn visible_controls(tree: &UiTree, node: NodeId, out: &mut Vec<(String, [i32; 4])>) {
    let Some(entry) = tree.node(node) else { return };
    if !tree.is_visible(node) {
        return;
    }
    let [l, t, r, b] = entry.rect;
    if r > l && b > t {
        out.push((entry.control_id.clone(), entry.rect));
    }
    for &child in entry.children() {
        visible_controls(tree, child, out);
    }
}

/// Why no task_bar window is open: the screen, whether the HUD is up, the player's nation, the registry entry's layout
/// (one shared asset or one per nation) and the windows that are open.
fn missing_task_bar(live: &Live<'_>) -> String {
    let front = &live.front;
    let entry = match front
        .content
        .profile
        .front_data()
        .windows
        .get(TASK_BAR)
        .map(|entry| &entry.layout)
    {
        None => "no registry entry".to_owned(),
        Some(None) => "a registry entry without a layout".to_owned(),
        Some(Some(WindowLayout::Shared(asset))) => format!("a registry entry with layout {asset:?}"),
        Some(Some(WindowLayout::ByNation(assets))) => {
            format!("a registry entry with a layout per nation {assets:?}")
        }
    };
    let open: Vec<_> = front
        .ui
        .windows
        .visible()
        .map(|(_, window)| window.name())
        .collect();
    format!(
        "no task_bar window is open: screen {}, HUD {}, player nation {:?}, {entry}; open windows {open:?}",
        front.screen().name(),
        if front.hud.is_some() { "up" } else { "down" },
        front.state().nation,
    )
}

fn measure(live: &Live<'_>) -> Result<(Bar, String, Option<u32>)> {
    let ui = &live.front.ui.windows;
    let id = ui.named_window(TASK_BAR).ok_or_else(|| missing_task_bar(live))?;
    let window = ui.window(id).ok_or("task_bar window unavailable")?;
    // LAY-040: a registry entry may give a layout per nation; the window holds the one for its nation.
    let nation = window.tree.nation();
    let layout = window
        .layout_asset()
        .ok_or_else(|| format!("the task_bar window has no layout for nation {nation:?}"))?
        .to_owned();
    let bottom = matches!(
        live.front
            .content
            .profile
            .front_data()
            .windows
            .get(TASK_BAR)
            .map(|entry| &entry.place),
        Some(Placement::Anchor(anchor)) if anchor.edge == AnchorEdge::Bottom && anchor.after.is_none()
    );
    let mut controls = Vec::new();
    if let Some(root) = window.tree.root() {
        visible_controls(&window.tree, root, &mut controls);
    }
    Ok((
        Bar {
            viewport: ui.viewport(),
            bottom,
            root: window.rect(),
            controls,
        },
        layout,
        nation,
    ))
}

/// Lays the UI out at each of `sizes` in turn, judges the task bar there, and restores the session's size.
pub(super) fn check(live: &mut Live<'_>, sizes: &[[u32; 2]]) -> Result<Reading> {
    let original = live.front.ui.windows.viewport();
    let scale = live.front.ui.windows.scale();
    let mut readings = Vec::new();
    let mut sizes = sizes.to_vec();
    sizes.dedup();
    let mut result = Ok(());
    let mut used = None;
    for &size in &sizes {
        live.front.resize_ui(size, scale);
        if let Err(error) = live.step().and_then(|()| live.step()) {
            result = Err(error);
            break;
        }
        match measure(live) {
            Ok((bar, layout, nation)) => {
                readings.push(judge(&bar));
                used = Some((layout, nation));
            }
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    live.front.resize_ui(original, scale);
    live.step()?;
    result?;
    let passed = readings.iter().all(|reading| reading.problems.is_empty());
    let warnings: Vec<_> = readings
        .iter()
        .flat_map(|reading| {
            reading
                .warnings
                .iter()
                .map(|warning| json!({"viewport": reading.viewport, "control": warning["control"], "past_px": warning["past_px"]}))
        })
        .collect();
    for warning in &warnings {
        eprintln!("warning: bottom bar: {warning}");
    }
    Ok(Reading::new(
        passed,
        json!({
            "layout": used.as_ref().map(|(layout, _)| layout),
            "nation": used.and_then(|(_, nation)| nation),
            "sizes": readings,
            "warnings": warnings,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(viewport: [u32; 2], bottom: bool, root: [i32; 4]) -> Bar {
        Bar {
            viewport,
            bottom,
            root,
            controls: vec![("base".into(), root)],
        }
    }

    /// TST-042A: a bottom-anchored task bar is centred within 1 px, at any viewport width.
    #[test]
    fn tst_042a_bottom_bar_is_centred_within_one_pixel() {
        let centred = judge(&bar([1280, 720], true, [128, 676, 1152, 720]));
        assert_eq!(centred.centre_offset_px, Some(0));
        assert!(centred.problems.is_empty(), "{centred:?}");
        // An odd spare width rounds down, as the anchor does.
        let odd = judge(&bar([1025, 768], true, [0, 724, 1024, 768]));
        assert_eq!(odd.centre_offset_px, Some(0));
        let one = judge(&bar([1280, 720], true, [129, 676, 1153, 720]));
        assert!(one.problems.is_empty(), "{one:?}");
        let off = judge(&bar([1280, 720], true, [130, 676, 1154, 720]));
        assert_eq!(off.centre_offset_px, Some(2));
        assert_eq!(off.problems.len(), 1, "{off:?}");
        // Another anchor is not judged for centring.
        let left = judge(&bar([1280, 720], false, [0, 676, 1024, 720]));
        assert_eq!(left.centre_offset_px, None);
        assert!(left.problems.is_empty());
    }

    /// TST-042A: a 1026-wide root on a 1024-wide viewport sits at x -1 as MAP-126 places it, and passes with its
    /// controls across its own width; the same root moved off centre fails.
    #[test]
    fn tst_042a_bottom_bar_wider_than_the_viewport_passes_as_placed() {
        let wide = judge(&bar([1024, 768], true, [-1, 724, 1025, 768]));
        assert_eq!(wide.centre_offset_px, Some(0));
        assert!(wide.problems.is_empty(), "{wide:?}");
        let shifted = judge(&bar([1024, 768], true, [-3, 724, 1023, 768]));
        assert_eq!(shifted.problems.len(), 2, "{shifted:?}");
    }

    #[test]
    fn tst_042a_bottom_bar_control_outside_the_viewport_fails() {
        let mut outside = bar([1024, 768], true, [0, 724, 1024, 768]);
        outside.controls.push(("btn_far".into(), [1000, 740, 1040, 760]));
        outside.controls.push(("btn_low".into(), [10, 760, 40, 790]));
        outside.controls.push(("btn_two".into(), [10, 740, 40, 770]));
        let reading = judge(&outside);
        assert_eq!(
            reading.outside,
            [
                json!({"control": "btn_far", "rect": [1000, 740, 1040, 760], "past_px": 16}),
                json!({"control": "btn_low", "rect": [10, 760, 40, 790], "past_px": 22}),
                json!({"control": "btn_two", "rect": [10, 740, 40, 770], "past_px": 2}),
            ]
        );
        assert!(reading.warnings.is_empty());
        assert_eq!(reading.problems.len(), 1);
    }

    /// Q-1964: a control 1 px past an edge (an image ending at y 769 on a 768-high viewport) passes with a warning
    /// listing it.
    #[test]
    fn tst_042a_bottom_bar_control_one_pixel_past_an_edge_warns() {
        let mut edge = bar([1024, 768], true, [0, 724, 1024, 768]);
        edge.controls.push(("img_a".into(), [100, 740, 200, 769]));
        edge.controls.push(("img_b".into(), [1000, 740, 1025, 760]));
        let reading = judge(&edge);
        assert!(reading.problems.is_empty(), "{reading:?}");
        assert!(reading.outside.is_empty());
        let warned: Vec<_> = reading
            .warnings
            .iter()
            .map(|warning| (warning["control"].clone(), warning["past_px"].clone()))
            .collect();
        assert_eq!(warned, [(json!("img_a"), json!(1)), (json!("img_b"), json!(1))]);
    }
}
