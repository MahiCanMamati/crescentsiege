//! The hot-key bar's layout groups (SKC-036): how many layouts it has, which one it shows at world entry, its
//! controls found in a window tree, and which groups are hidden while a layout shows. `cs-client` runs the bar with
//! these and `cs-viewer` draws the bar's world-entry state with them, so the two can't drift (ENG-160, Q-2226).

use cs_formats::layout::NodeKind;

use crate::{
    Origin, Profile,
    engine::{
        items_ui::{HotkeyLayout, WindowBindings, window_bindings},
        ui_bindings::{Tree, child_path},
    },
};

use super::{Settings, Window};

/// How many layouts the bar switches between: `hotkeys.layouts` (1 to 4, default 2), no more than the rows
/// `hotkeys.window.layouts` authors when it authors any.
pub fn layout_count(profile: &Profile, layouts: &[HotkeyLayout]) -> u8 {
    let count = profile.int("hotkeys.layouts").unwrap_or(2).clamp(1, 4) as u8;
    let authored = layouts.len() as u8;
    if authored == 0 { count } else { authored.min(count) }
}

/// The layout the bar shows at world entry (SKC-036): `hotkeys.window.start_layout`, or the first layout when that
/// is not one of [`layout_count`]'s.
// Q-2226
pub fn start_layout(profile: &Profile, layouts: &[HotkeyLayout]) -> u8 {
    let start = Settings::from_profile(profile).start_layout;
    if start < layout_count(profile, layouts) {
        start
    } else {
        0
    }
}

/// The bar's control bindings: `hotkeys.window.ids` and `.search`, with the older `iwn.windows.hotkeys` entry's IDs
/// (and its search, unless a profile file sets `hotkeys.window.search`) filling what they leave out.
pub fn bindings(profile: &Profile) -> WindowBindings {
    let mut bindings = Window::Hotkeys.bindings(profile);
    if let Some(previous) = window_bindings(profile).remove(Window::Hotkeys.name()) {
        for (id, control) in previous.ids {
            bindings.ids.entry(id).or_insert(control);
        }
        if !matches!(profile.origin("hotkeys.window.search"), Some(Origin::File(_))) {
            bindings.search = previous.search.or(bindings.search);
        }
    }
    bindings
}

/// The layout group `name` (a window node) in the bar's tree.
pub fn group<T: Tree>(tree: &T, bindings: &WindowBindings, name: &str) -> Option<T::Id> {
    lookup(tree, bindings, None, name, |kind| {
        matches!(kind, NodeKind::Window { .. })
    })
}

/// The bar's control `name` of a `kind`, inside `group` when one is given, else by the bindings' search path.
pub fn lookup<T: Tree>(
    tree: &T,
    bindings: &WindowBindings,
    group: Option<T::Id>,
    name: &str,
    kind: impl Fn(&NodeKind) -> bool,
) -> Option<T::Id> {
    let root = tree.root()?;
    let qualified = group
        .and_then(|id| tree.node(id))
        .map(|node| format!("{}/{name}", node.control_id));
    let canonical = qualified
        .as_deref()
        .filter(|id| bindings.has_id(id))
        .unwrap_or(name);
    let id = bindings.id(canonical);
    if id.is_empty() || bindings.search.as_ref().is_some_and(Vec::is_empty) {
        return None;
    }
    if id.contains('/') || canonical.contains('/') {
        return child_path(tree, root, id, kind);
    }
    if let Some(group) = group {
        return child_path(tree, group, id, kind);
    }
    let Some(selectors) = &bindings.search else {
        return child_path(tree, root, id, kind);
    };
    let mut discovered = vec![root];
    for selector in selectors {
        let parent = if selector.is_empty() || selector.eq_ignore_ascii_case("root") {
            Some(root)
        } else {
            let path = bindings.id(selector);
            let group_kind = |kind: &NodeKind| matches!(kind, NodeKind::Window { .. });
            let node = if path.contains('/') {
                child_path(tree, root, path, group_kind)
            } else {
                discovered
                    .iter()
                    .find_map(|&parent| child_path(tree, parent, path, group_kind))
            };
            discovered.extend(node);
            node
        };
        if let Some(control) = parent.and_then(|parent| child_path(tree, parent, id, &kind)) {
            return Some(control);
        }
    }
    None
}

/// One layout row's group in the bar's tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutGroup<Id> {
    /// The row's index in `hotkeys.window.layouts`.
    pub layout: usize,
    /// The row's group node.
    pub node: Id,
    /// Whether the group is hidden: every group but the shown layout's is (SKC-036).
    pub hidden: bool,
}

/// The group of each row of `layouts` that names one found in the bar's tree, in row order, each hidden unless it
/// is layout `shown`'s. A caller hides and shows the nodes as these say; with `shown` from [`start_layout`] that is
/// the bar's world-entry state (SKC-036, ENG-160).
// Q-2226
pub fn layout_groups<T: Tree>(
    tree: &T,
    bindings: &WindowBindings,
    layouts: &[HotkeyLayout],
    shown: u8,
) -> Vec<LayoutGroup<T::Id>> {
    layouts
        .iter()
        .enumerate()
        .filter_map(|(layout, row)| {
            let node = group(tree, bindings, row.group.as_deref()?)?;
            Some(LayoutGroup {
                layout,
                node,
                hidden: layout != usize::from(shown),
            })
        })
        .collect()
}
