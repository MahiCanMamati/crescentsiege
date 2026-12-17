//! TST-042A's HUD after entering (Q-1964): `progress_exp` resolves in at least one window, no inventory confirm
//! prompt shows with no confirmation pending, and at least one monster or NPC the client holds has a display name.

use cs_engine::assets::Result;
use cs_formats::layout::{NodeKind, TextValue};
use cs_profile::engine::hud::WindowRole;
use cs_ui::{NodeId, tree::UiTree};
use cs_world::entities::Kind;
use serde::Serialize;
use serde_json::json;

use super::{Live, Reading, binding, press_action, tap};
use crate::{hud, items::inventory};

/// Where the experience bar was looked for: a window (a task-bar variant as `task_bar.<group>`) and the control
/// `progress_exp` resolved to there, if any.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct ExpLookup {
    pub window: String,
    pub control: Option<String>,
}

/// HUD-032 (Q-1964): experience shows somewhere, so `progress_exp` resolves in at least one window (either task-bar
/// variant or the status bar). When it resolves nowhere the check fails and says where it looked.
pub(super) fn experience_problem(lookups: &[ExpLookup]) -> Option<String> {
    if lookups.iter().any(|lookup| lookup.control.is_some()) {
        return None;
    }
    let looked: Vec<_> = lookups.iter().map(|lookup| lookup.window.as_str()).collect();
    Some(format!(
        "progress_exp resolves in no window, so experience shows nowhere (looked in: {})",
        if looked.is_empty() {
            "no loaded window".to_owned()
        } else {
            looked.join(", ")
        }
    ))
}

/// `progress_exp` in each loaded window that may hold it, as the HUD resolves it (HUD-032): the task bar's two
/// variants and the status bar.
pub(super) fn experience_lookups(live: &Live<'_>) -> Result<Vec<ExpLookup>> {
    let front = &live.front;
    let hud = front.hud.as_ref().ok_or("no HUD in the world")?;
    let profile = &front.content.profile;
    let task_bar = hud::TASK_BAR_VARIANTS.map(Some);
    let mut lookups = Vec::new();
    for (role, variants) in [
        (WindowRole::TaskBar, &task_bar[..]),
        (WindowRole::HpBar, &[None][..]),
    ] {
        let Some(window) = hud.windows.id(role).and_then(|id| front.ui.windows.window(id)) else {
            continue;
        };
        let tree = &window.tree;
        for &variant in variants {
            let lookup = hud::windows::Lookup::new(profile, role, tree, variant);
            lookups.push(ExpLookup {
                window: variant.map_or_else(
                    || role.name().to_owned(),
                    |group| format!("{}.{group}", role.name()),
                ),
                control: lookup
                    .find(tree, "progress_exp")
                    .and_then(|node| tree.node(node))
                    .map(|node| node.control_id.clone()),
            });
        }
    }
    Ok(lookups)
}

/// The experience check after entering the world.
pub(super) fn experience(live: &Live<'_>) -> Result<Reading> {
    let lookups = experience_lookups(live)?;
    let problem = experience_problem(&lookups);
    Ok(Reading::new(
        problem.is_none(),
        json!({"progress_exp": lookups, "problem": problem}),
    ))
}

/// The layout's literal text of a text control, `None` for a string ID or no text.
fn authored_literal(tree: &UiTree, node: NodeId) -> Option<String> {
    match &tree.node(node)?.kind {
        NodeKind::Text(text) => match &text.text {
            Some(TextValue::Literal(literal)) => Some(literal.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// One inventory control as shown: its control ID and text, and whether it is visible.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Shown {
    pub control: String,
    pub text: Option<String>,
    pub visible: bool,
}

/// With no confirmation pending, no confirm-prompt control is visible, and no other visible text of the window
/// shows a prompt's text.
pub(super) fn stray_prompts(
    pending: bool,
    prompts: &[Shown],
    texts: &[Shown],
    prompt_texts: &[String],
) -> Vec<String> {
    if pending {
        return Vec::new();
    }
    let mut problems: Vec<_> = prompts
        .iter()
        .filter(|prompt| prompt.visible)
        .map(|prompt| {
            format!(
                "inventory.{} is shown with no confirmation pending",
                prompt.control
            )
        })
        .collect();
    problems.extend(texts.iter().filter(|text| text.visible).filter_map(|text| {
        let shown = text.text.as_deref()?;
        (!shown.trim().is_empty() && prompt_texts.iter().any(|prompt| prompt == shown)).then(|| {
            format!(
                "inventory.{} shows the confirm prompt {shown:?} with no confirmation pending",
                text.control
            )
        })
    }));
    problems
}

fn collect(tree: &UiTree, node: NodeId, out: &mut Vec<(NodeId, String)>) {
    let Some(entry) = tree.node(node) else { return };
    out.push((node, entry.control_id.clone()));
    for &child in entry.children() {
        collect(tree, child, out);
    }
}

/// The inventory check, with the inventory open: its prompts and texts against [`stray_prompts`].
pub(super) fn inventory_prompts(live: &Live<'_>) -> Result<Reading> {
    let front = &live.front;
    let hud = front.hud.as_ref().ok_or("no HUD in the world")?;
    let ui = &front.ui.windows;
    let id = hud
        .item_windows
        .id(inventory::NAME)
        .ok_or("the release has no inventory window")?;
    let window = ui.window(id).ok_or("inventory window unavailable")?;
    if !window.visible() {
        return Err("the inventory did not open".into());
    }
    let tree = &window.tree;
    let pending = hud.items.inventory.confirm_pending();
    let prompt_nodes: Vec<_> = inventory::PROMPT_CONTROLS
        .iter()
        .flat_map(|roles| roles.iter())
        .filter_map(|role| Some((hud.item_windows.control(ui, inventory::NAME, role)?, *role)))
        .collect();
    let prompts: Vec<_> = prompt_nodes
        .iter()
        .map(|&(node, role)| Shown {
            control: role.to_owned(),
            text: tree.node(node).and_then(|node| node.text.clone()),
            visible: tree.is_visible(node),
        })
        .collect();
    let mut nodes = Vec::new();
    if let Some(root) = tree.root() {
        collect(tree, root, &mut nodes);
    }
    let texts: Vec<_> = nodes
        .into_iter()
        .filter(|(node, _)| prompt_nodes.iter().all(|(prompt, _)| prompt != node))
        .map(|(node, control)| Shown {
            control,
            text: tree
                .node(node)
                .and_then(|node| node.text.clone())
                .or_else(|| authored_literal(tree, node)),
            visible: tree.is_visible(node),
        })
        .collect();
    let language = &front.options.language;
    let prompt_texts: Vec<String> = ["items.destroy_confirm", "items.bag_confirm"]
        .into_iter()
        .map(|id| front.content.strings.resolve(language, id).text.into_owned())
        .collect();
    let problems = stray_prompts(pending, &prompts, &texts, &prompt_texts);
    Ok(Reading::new(
        problems.is_empty(),
        json!({"confirm_pending": pending, "prompts": prompts, "problems": problems}),
    ))
}

fn inventory_shown(live: &Live<'_>) -> bool {
    live.front.hud.as_ref().is_some_and(|hud| {
        hud.item_windows
            .id(inventory::NAME)
            .and_then(|id| live.front.ui.windows.window(id))
            .is_some_and(|window| window.visible())
    })
}

/// Opens the inventory with its key as a player would, checks its prompts, and closes it again.
pub(super) fn open_inventory_and_check(live: &mut Live<'_>) -> Result<Reading> {
    let action = [
        "window:inventory",
        "window_keep:inventory",
        "window_open:inventory",
    ]
    .into_iter()
    .find(|action| binding(&live.front.content.profile, action).is_ok())
    .ok_or("no input opens the inventory")?;
    let was_shown = inventory_shown(live);
    if !was_shown {
        press_action(live, action)?;
        live.until("the inventory open", |front| {
            front.hud.as_ref().is_some_and(|hud| {
                hud.item_windows
                    .id(inventory::NAME)
                    .and_then(|id| front.ui.windows.window(id))
                    .is_some_and(|window| window.visible())
            })
        })?;
    }
    for _ in 0..3 {
        live.step()?;
    }
    let mut reading = inventory_prompts(live)?;
    if let Some(fields) = reading.measured.as_object_mut() {
        fields.insert("opened_by".into(), json!(action));
    }
    if !was_shown {
        if action.starts_with("window:") {
            press_action(live, action)?;
        } else {
            tap(live, "Escape")?;
        }
    }
    Ok(reading)
}

/// A monster or NPC the client holds, with the display name it resolves.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Named {
    pub kind: &'static str,
    pub template: u32,
    pub name: String,
}

/// MSG-009A (Q-1964): each nameless monster or NPC template, as a warning naming it (a client's own missing name
/// rows stay nameless, MAP-254).
pub(super) fn nameless(named: &[Named]) -> Vec<String> {
    named
        .iter()
        .filter(|entity| entity.name.trim().is_empty())
        .map(|entity| format!("{} template {} has no display name", entity.kind, entity.template))
        .collect()
}

/// Q-1964: the names check passes when at least one monster or NPC the client holds has a display name.
pub(super) fn names_problem(named: &[Named]) -> Option<String> {
    (!named.iter().any(|entity| !entity.name.trim().is_empty())).then(|| {
        format!(
            "none of the {} monster or NPC templates the client holds has a display name",
            named.len()
        )
    })
}

/// The names reading for the monsters and NPCs the client holds: passed when one has a display name, each nameless
/// template a logged warning. Holding none skips the check, logged (Q-1964).
pub(super) fn judge_names(named: &[Named]) -> Reading {
    if named.is_empty() {
        let reason = "the client holds no monster or NPC to name".to_owned();
        eprintln!("step 13 (names) skipped: {reason}");
        return Reading::new(true, json!({"checked": named, "skipped": reason}));
    }
    let warnings = nameless(named);
    for warning in &warnings {
        eprintln!("warning: names: {warning}");
    }
    let problem = names_problem(named);
    Reading::new(
        problem.is_none(),
        json!({"checked": named, "warnings": warnings, "problem": problem}),
    )
}

/// The names check: the monsters and NPCs the client holds around the character, by the client's own name rule.
pub(super) fn names(live: &Live<'_>) -> Result<Reading> {
    Ok(judge_names(&held(live)?))
}

/// The monster and NPC templates the client holds, with the names it resolves for them, once each.
fn held(live: &Live<'_>) -> Result<Vec<Named>> {
    let front = &live.front;
    let store = front.world_entities().ok_or("world entities unavailable")?;
    let language = &front.options.language;
    let mut named: Vec<_> = store
        .remote()
        .filter_map(|entity| {
            let kind = match entity.kind {
                Kind::Monster => "monster",
                Kind::Npc => "NPC",
                _ => return None,
            };
            Some(Named {
                kind,
                template: entity.template,
                name: front.content.entity_name(language, entity).into_owned(),
            })
        })
        .collect();
    named.sort_by(|a, b| (a.kind, a.template).cmp(&(b.kind, b.template)));
    named.dedup();
    Ok(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looked(window: &str, control: Option<&str>) -> ExpLookup {
        ExpLookup {
            window: window.into(),
            control: control.map(Into::into),
        }
    }

    /// Q-1964: `progress_exp` resolving in any one window (a task-bar variant or the status bar) passes; resolving in
    /// none fails and says where it looked.
    #[test]
    fn tst_042a_experience_bar_resolving_in_no_window_fails() {
        let task_bar_only = [
            looked("task_bar.base_task00", Some("progress_exp")),
            looked("task_bar.base_task01", None),
            looked("hp_bar", None),
        ];
        assert_eq!(experience_problem(&task_bar_only), None);
        let status_bar_only = [
            looked("task_bar.base_task00", None),
            looked("hp_bar", Some("bar_level")),
        ];
        assert_eq!(experience_problem(&status_bar_only), None);
        let nowhere = [looked("task_bar.base_task00", None), looked("hp_bar", None)];
        assert_eq!(
            experience_problem(&nowhere).as_deref(),
            Some(
                "progress_exp resolves in no window, so experience shows nowhere (looked in: task_bar.base_task00, \
                 hp_bar)"
            )
        );
        assert!(experience_problem(&[]).is_some_and(|problem| problem.contains("no loaded window")));
    }

    fn shown(control: &str, text: Option<&str>, visible: bool) -> Shown {
        Shown {
            control: control.into(),
            text: text.map(Into::into),
            visible,
        }
    }

    /// TST-042A: with the inventory open and no confirmation pending, a visible destroy or bag prompt fails, and so
    /// does any visible text showing a prompt's text.
    #[test]
    fn tst_042a_inventory_prompt_shown_without_a_pending_confirmation_fails() {
        let prompt_texts = ["Destroy?".to_owned(), "Open the bag?".to_owned()];
        let hidden = [shown("string_Destroy", Some("Destroy?"), false)];
        let texts = [shown("text_gold", Some("100"), true)];
        assert!(stray_prompts(false, &hidden, &texts, &prompt_texts).is_empty());

        let visible = [shown("string_Destroy", Some("Destroy?"), true)];
        assert_eq!(
            stray_prompts(false, &visible, &texts, &prompt_texts),
            ["inventory.string_Destroy is shown with no confirmation pending"]
        );
        assert!(stray_prompts(true, &visible, &texts, &prompt_texts).is_empty());

        let stray = [shown("str_question", Some("Open the bag?"), true)];
        assert_eq!(
            stray_prompts(false, &hidden, &stray, &prompt_texts),
            [
                "inventory.str_question shows the confirm prompt \"Open the bag?\" with no confirmation pending"
            ]
        );
    }

    /// Q-1964: one named monster or NPC passes the names check; each nameless template is a warning naming it, and
    /// no name at all fails.
    #[test]
    fn tst_042a_nameless_monsters_warn_and_no_name_at_all_fails() {
        let named = [
            Named {
                kind: "monster",
                template: 1,
                name: "Practice target".into(),
            },
            Named {
                kind: "NPC",
                template: 7,
                name: String::new(),
            },
        ];
        assert_eq!(nameless(&named), ["NPC template 7 has no display name"]);
        assert_eq!(names_problem(&named), None);
        assert!(nameless(&named[..1]).is_empty());
        assert_eq!(
            names_problem(&named[1..]).as_deref(),
            Some("none of the 1 monster or NPC templates the client holds has a display name")
        );
        assert!(judge_names(&named).passed);
        assert!(!judge_names(&named[1..]).passed);
    }

    /// Q-1964: holding no monster or NPC skips the names check, passing and saying why.
    #[test]
    fn tst_042a_names_check_holding_none_skips() {
        let reading = judge_names(&[]);
        assert!(reading.passed);
        assert_eq!(
            reading.measured["skipped"],
            json!("the client holds no monster or NPC to name")
        );
    }
}
