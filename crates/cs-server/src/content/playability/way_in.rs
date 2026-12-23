//! TST-041's way in (Q-2194, Q-2195, Q-2196): a release with a front end gives every nation a path from login to the
//! world. The roles GST-052A and GST-104A need to log in, select or create a character and start must resolve in the
//! layout each nation gets, and a role the profile turns off (CONV-062, an empty `profile/ui/screens.toml` path) is
//! an error here, as nothing else lets a player in. A window whose registry entry says `form = "older"` (LAY-040,
//! MAP-198A) meets it by the older route instead: Enter and `start_region` for select, the name entry and the race
//! and class buttons for create. A window is never taken for an older one because a role is missing.
//!
//! The roles' paths come from `cs_profile::engine::front::screen_path`, the same resolution the client's front end
//! makes at run time (GST-012), and are looked up in each nation's layout as the client looks them up in its tree.

use std::collections::{BTreeMap, BTreeSet};

use cs_formats::{
    layout::{
        self, Layout,
        registry::{self, WindowForm, WindowRegistry},
    },
    table::Value,
};
use cs_pack_core::AssetKind;
use cs_profile::{
    Profile,
    engine::front::{self, CreationTables},
};

use super::{hud::nation_layouts, read_client_asset};
use crate::content::{ContentBundle, ContentDiagnostics, ContentProblem};

const LOGIN: &str = "login";
const SELECT: &str = "character_select";
const CREATE: &str = "character_create";
const WINDOWS: [&str; 3] = [LOGIN, SELECT, CREATE];

/// What the way in needs to know of one nation (GST-110): the races and class slots its create screen offers
/// (GST-115, GST-117), and its select scene (GST-080) with whether that scene has a `start_region`.
#[derive(Debug, Clone, Default)]
struct Nation {
    races: Vec<u32>,
    slots: Vec<u32>,
    scene: Option<(String, bool)>,
}

/// One thing a window's layout must give a nation.
enum Need {
    /// The role resolves.
    Role(&'static str),
    /// At least one element of a role family resolves (`race_button.{race}`, `class_button.{slot}`), over the
    /// nation's indices.
    AnyOf(&'static str, Vec<u32>),
}

/// The roles each window needs of its layout, by its form (TST-041). Login, either form: the credential entries
/// (GST-041). Select, current form: `start`, `create`, `class` and `level` (GST-092, GST-104A); older form: none
/// (`select_or_create` stands in, see [older_select]). Create, current form: the race, class and name groups
/// (GST-114); older form: `name`, `create` and at least one race and one class button (Q-2195).
fn needs(window: &str, form: WindowForm, nation: &Nation) -> Vec<Need> {
    let roles = |roles: &[&'static str]| roles.iter().map(|role| Need::Role(role)).collect();
    match (window, form) {
        (LOGIN, _) => roles(&["account", "password"]),
        (SELECT, WindowForm::Current) => roles(&["start", "create", "class", "level"]),
        (CREATE, WindowForm::Current) => roles(&["race_group", "class_group", "name_group"]),
        (CREATE, WindowForm::Older) => vec![
            Need::Role("name"),
            Need::Role("create"),
            Need::AnyOf("race_button", nation.races.clone()),
            Need::AnyOf("class_button", nation.slots.clone()),
        ],
        _ => Vec::new(),
    }
}

pub(super) fn check(bundle: &ContentBundle, diagnostics: &mut ContentDiagnostics) {
    let front = bundle.profile.front_data();
    let nations = nations(&bundle.profile, &front.creation);
    let mut read_layout = |asset: &str| {
        read_client_asset(&bundle.resolver, asset, AssetKind::Layout)
            .and_then(|bytes| layout::read(&bytes).map_err(|error| error.to_string()))
    };
    check_way_in(
        &bundle.profile,
        &front.windows,
        &nations,
        &mut read_layout,
        &mut diagnostics.problems,
    );
}

/// Each nation the profile offers, with its races (the `races` rows of that nation), class slots (the slots
/// GST-117 gives a class for that nation) and select scene (the nation's `select_scene`, as the client resolves it).
fn nations(profile: &Profile, creation: &CreationTables) -> BTreeMap<u32, Nation> {
    let race_nations: Vec<(u32, Option<u64>)> = match creation.table("races") {
        Some(table) => table
            .rows()
            .filter_map(|row| {
                let id = match row.key() {
                    cs_formats::table::KeyRef::U32(id) => id,
                    _ => return None,
                };
                let nation = match row.get("nation") {
                    Some(Value::UInt(nation)) => Some(nation),
                    _ => None,
                };
                Some((id, nation))
            })
            .collect(),
        None => creation.race_ids().into_iter().map(|id| (id, None)).collect(),
    };
    creation
        .nation_ids()
        .into_iter()
        .map(|nation| {
            let races = race_nations
                .iter()
                .filter(|(_, only)| only.is_none_or(|only| only == u64::from(nation)))
                .map(|&(race, _)| race)
                .collect();
            let slots = (0..=u32::from(u8::MAX))
                .filter(|&slot| creation.class_for_slot(nation, slot).is_some())
                .collect();
            let scene = creation
                .table("nations")
                .and_then(|table| table.get(nation))
                .and_then(|row| match row.get("select_scene") {
                    Some(Value::Asset(id) | Value::Str(id)) => Some(id.to_owned()),
                    _ => None,
                })
                .map(|id| {
                    let region = profile
                        .structured_file(&id)
                        .is_some_and(|doc| doc.contains_key("start_region"));
                    (id, region)
                });
            (nation, Nation { races, slots, scene })
        })
        .collect()
}

/// The check behind [check], on a loaded profile, its window registry, the nations it offers and a layout reader.
/// A release whose registry has neither a login nor a character select window has no front end and is not checked.
fn check_way_in(
    profile: &Profile,
    registry: &WindowRegistry,
    nations: &BTreeMap<u32, Nation>,
    read_layout: &mut dyn FnMut(&str) -> Result<Layout, String>,
    problems: &mut Vec<ContentProblem>,
) {
    if !registry.contains_key(LOGIN) && !registry.contains_key(SELECT) {
        return;
    }
    let mut layouts: BTreeMap<String, Result<Layout, String>> = BTreeMap::new();
    for name in WINDOWS {
        let Some(window) = registry.get(name) else {
            problems.push(ContentProblem::asset(
                registry::ASSET_ID,
                format!("TST-041 way in: window {name}: missing window registry entry, for every nation"),
            ));
            continue;
        };
        let (label, question) = match window.form {
            WindowForm::Current => (name.to_owned(), "Q-2194"),
            WindowForm::Older => (format!("{name} (older form)"), "Q-2195"),
        };
        // The asset, role and outcome of each unmet need, with the nations it is unmet for.
        let mut unmet: BTreeMap<(String, String, String), BTreeSet<u32>> = BTreeMap::new();
        for (&nation, facts) in nations {
            if window.form == WindowForm::Older && name == SELECT {
                for (asset, detail) in older_select(profile, facts) {
                    unmet
                        .entry((asset, "start".to_owned(), detail))
                        .or_default()
                        .insert(nation);
                }
            }
            let (variants, uncovered) = nation_layouts(window, nation);
            if uncovered {
                problems.push(ContentProblem::asset(
                    registry::ASSET_ID,
                    format!("TST-041 way in: window {label}: missing layout for nation {nation}"),
                ));
            }
            let needs = needs(name, window.form, facts);
            for asset in variants {
                let layout = layouts
                    .entry(asset.to_owned())
                    .or_insert_with(|| read_layout(asset));
                let layout = match layout {
                    Ok(layout) => layout,
                    Err(error) => {
                        problems.push(ContentProblem::asset(
                            asset,
                            format!("TST-041 way in: window {label}, nation {nation}: {error}"),
                        ));
                        continue;
                    }
                };
                for need in &needs {
                    let (role, outcome) = match need {
                        Need::Role(role) => ((*role).to_owned(), outcome(profile, name, role, layout)),
                        Need::AnyOf(family, indices) => (
                            format!("{family}.*"),
                            any_of(profile, name, family, indices, layout),
                        ),
                    };
                    if let Some(outcome) = outcome {
                        let asset = if outcome.turned_off {
                            front::SCREENS_FILE
                        } else {
                            asset
                        };
                        unmet
                            .entry((asset.to_owned(), role, outcome.detail))
                            .or_default()
                            .insert(nation);
                    }
                }
            }
        }
        for ((asset, role, detail), nations) in unmet {
            let nations = nations.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
            let nations = if nations.contains(',') {
                format!("nations {nations}")
            } else {
                format!("nation {nations}")
            };
            problems.push(ContentProblem::asset(
                asset,
                format!("TST-041 way in: window {label}: role {role} {detail}, for {nations} ({question})"),
            ));
        }
    }
}

/// The older select window's way in (Q-2195, Q-2196): it has no start button, so `front.select.select_or_create`
/// must be true (GST-104A), and a nation that has a select scene (GST-080) starts by a press in its `start_region`
/// too, so that scene must have one. A nation with no select scene starts by Enter alone. Each unmet part is the
/// asset to name and the detail.
fn older_select(profile: &Profile, nation: &Nation) -> Vec<(String, String)> {
    let mut unmet = Vec::new();
    if profile.bool("front.select.select_or_create") != Some(true) {
        unmet.push((
            front::FRONT_FILE.to_owned(),
            "has no way in: front.select.select_or_create is not true".to_owned(),
        ));
    }
    // Q-2196: the one place the select scene decides; an older client without select scenes needs no region.
    if let Some((scene, false)) = &nation.scene {
        unmet.push((
            scene.clone(),
            "has no way in: the nation's select scene has no start_region".to_owned(),
        ));
    }
    unmet
}

struct Outcome {
    /// The profile maps the role to no control (CONV-062).
    turned_off: bool,
    detail: String,
}

/// Why `role` of `window` does not resolve in `layout`, or `None` when it resolves or the profile leaves it unused
/// (GST-104A: `start` with `front.select.select_or_create`, where Enter and `start_region` start).
fn outcome(profile: &Profile, window: &str, role: &str, layout: &Layout) -> Option<Outcome> {
    if front::screen_role_unused(profile, window, role) {
        return None;
    }
    let path = front::screen_path(profile, window, role).unwrap_or_default();
    if path.is_empty() {
        return Some(Outcome {
            turned_off: true,
            detail: "is turned off (mapped to no control)".to_owned(),
        });
    }
    (!resolves(layout, &path)).then(|| Outcome {
        turned_off: false,
        detail: format!("(path {path}) did not resolve"),
    })
}

/// Why no element of `family` (over `indices`) resolves in `layout`, or `None` when one does (Q-2195).
fn any_of(
    profile: &Profile,
    window: &str,
    family: &str,
    indices: &[u32],
    layout: &Layout,
) -> Option<Outcome> {
    let found = indices.iter().any(|index| {
        front::screen_path(profile, window, &format!("{family}.{index}"))
            .is_some_and(|path| !path.is_empty() && resolves(layout, &path))
    });
    let indices = indices.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    (!found).then(|| Outcome {
        turned_off: false,
        detail: format!("did not resolve for any of the nation's indices ({indices})"),
    })
}

fn resolves(layout: &Layout, path: &str) -> bool {
    layout.root.find_path(path.split('/')).is_some()
}

#[cfg(test)]
mod tests {
    use cs_profile::{
        MANIFEST_ID, MemorySource,
        engine::{engine_tables, profile_schema},
    };

    use super::*;

    fn profile(files: &[(&str, &str)]) -> Profile {
        let source = files.iter().fold(
            MemorySource::new().with(
                MANIFEST_ID,
                "name = 'way_in'\nversion = '1.0.0'\nprofile_api = '3.0'\n",
            ),
            |source, (id, text)| source.with(*id, *text),
        );
        Profile::load(&source, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap()
    }

    /// A layout whose root holds these controls; `group/child` adds `child` inside the window `group`.
    fn layout_with(controls: &[&str]) -> String {
        let mut out =
            String::from("format=1\ndesign_size=[100,100]\n[root]\nkind='window'\nrect=[0,0,100,100]\n");
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for control in controls {
            match control.split_once('/') {
                Some((group, child)) => groups.entry(group).or_default().push(child),
                None => {
                    groups.entry(control).or_default();
                }
            }
        }
        for (id, children) in groups {
            out.push_str(&format!(
                "[[root.children]]\nkind='window'\nid='{id}'\nrect=[0,0,10,10]\n"
            ));
            for child in children {
                out.push_str(&format!(
                    "[[root.children.children]]\nkind='button'\nid='{child}'\nrect=[0,0,5,5]\n"
                ));
            }
        }
        out
    }

    const LOGIN_CONTROLS: &[&str] = &["panel_account/account", "panel_account/password"];
    const SELECT_CONTROLS: &[&str] = &["start", "create", "info_class", "info_level"];
    const CREATE_CONTROLS: &[&str] = &["races", "classes", "name"];

    /// The registry of a front end whose select and create windows are by nation (nations 1 and 2).
    const WINDOWS: &str = "[login]\nlayout = 'ui/login.cslayout'\n\
        [character_select]\nlayout = { 1 = 'ui/select_1.cslayout', 2 = 'ui/select_2.cslayout' }\n\
        [character_create]\nlayout = { 1 = 'ui/create_1.cslayout', 2 = 'ui/create_2.cslayout' }\n";

    /// Nations 1 and 2, each with its own race (1, 2), class slot 1 and no select scene.
    fn two_nations() -> BTreeMap<u32, Nation> {
        [1, 2]
            .map(|id| {
                (
                    id,
                    Nation {
                        races: vec![id],
                        slots: vec![1],
                        scene: None,
                    },
                )
            })
            .into()
    }

    /// The errors the check reports for this profile, registry and set of layouts, over nations 1 and 2.
    fn errors(profile: &Profile, windows: &str, layouts: &[(&str, String)]) -> Vec<String> {
        errors_for(profile, windows, layouts, &two_nations())
    }

    /// [errors], over these nations.
    fn errors_for(
        profile: &Profile,
        windows: &str,
        layouts: &[(&str, String)],
        nations: &BTreeMap<u32, Nation>,
    ) -> Vec<String> {
        let registry = registry::read(windows.as_bytes()).unwrap();
        let layouts: BTreeMap<&str, &String> = layouts.iter().map(|(id, text)| (*id, text)).collect();
        let mut read = |asset: &str| {
            let text = layouts
                .get(asset)
                .ok_or_else(|| format!("missing asset {asset}"))?;
            layout::read(text.as_bytes()).map_err(|error| error.to_string())
        };
        let mut problems = Vec::new();
        check_way_in(profile, &registry, nations, &mut read, &mut problems);
        problems.iter().map(ToString::to_string).collect()
    }

    /// Every layout of [WINDOWS], each complete, with nation 2's select bar built from `select_2`.
    fn layouts(select_2: &[&str]) -> Vec<(&'static str, String)> {
        vec![
            ("ui/login.cslayout", layout_with(LOGIN_CONTROLS)),
            ("ui/select_1.cslayout", layout_with(SELECT_CONTROLS)),
            ("ui/select_2.cslayout", layout_with(select_2)),
            ("ui/create_1.cslayout", layout_with(CREATE_CONTROLS)),
            ("ui/create_2.cslayout", layout_with(CREATE_CONTROLS)),
        ]
    }

    /// TST-041 (Q-2194): a complete front end, every way-in role resolving in each nation's layout, is clean.
    #[test]
    fn q2194_tst_041_a_complete_front_end_has_no_way_in_error() {
        assert_eq!(
            errors(&profile(&[]), WINDOWS, &layouts(SELECT_CONTROLS)),
            Vec::<String>::new()
        );
    }

    /// TST-041 (Q-2194): one nation's select layout lacks `start`: the error names that nation, the window and the
    /// role, and the other nation, whose layout has it, is not named.
    #[test]
    fn q2194_tst_041_a_select_layout_without_start_names_its_nation() {
        let found = errors(
            &profile(&[]),
            WINDOWS,
            &layouts(&["create", "info_class", "info_level"]),
        );
        assert_eq!(
            found,
            [
                "ui/select_2.cslayout: TST-041 way in: window character_select: role start (path start) did not \
              resolve, for nation 2 (Q-2194)"
            ],
        );
    }

    /// TST-041, CONV-062 (Q-2194): a `start` the profile turns off (an empty path) is still an error, for every
    /// nation; so are the select bar's other roles and the create screen's groups.
    #[test]
    fn q2194_conv_062_a_way_in_role_turned_off_is_still_an_error() {
        let profile = profile(&[(
            front::SCREENS_FILE,
            "[character_select]\nstart = ''\nlevel = ''\n[character_create]\nname_group = ''\n",
        )]);
        let found = errors(&profile, WINDOWS, &layouts(SELECT_CONTROLS));
        let turned_off = |window: &str, role: &str| {
            format!(
                "profile/ui/screens.toml: TST-041 way in: window {window}: role {role} is turned off (mapped to no \
                 control), for nations 1, 2 (Q-2194)"
            )
        };
        assert_eq!(
            found,
            [
                turned_off("character_select", "level"),
                turned_off("character_select", "start"),
                turned_off("character_create", "name_group"),
            ],
        );
    }

    /// GST-104A (Q-2132): with `front.select.select_or_create` the select window need not have `start`, so its
    /// absence is not an error; its other roles still are.
    #[test]
    fn gst_104a_select_or_create_needs_no_start() {
        let profile = profile(&[(front::FRONT_FILE, "[select]\nselect_or_create = true\n")]);
        let found = errors(&profile, WINDOWS, &layouts(&["create", "info_class"]));
        assert_eq!(
            found,
            [
                "ui/select_2.cslayout: TST-041 way in: window character_select: role level (path info_level) did not \
              resolve, for nation 2 (Q-2194)"
            ],
        );
    }

    /// TST-041 (Q-2194, Q-2196): the login's credential entries (not its world list) and a missing create window or nation layout are errors; a release
    /// without a login or select window has no front end and is not checked.
    #[test]
    fn q2194_tst_041_login_roles_missing_windows_and_no_front_end() {
        let windows = "[login]\nlayout = 'ui/login.cslayout'\n\
            [character_select]\nlayout = { 1 = 'ui/select_1.cslayout' }\n";
        let found = errors(
            &profile(&[]),
            windows,
            &[
                (
                    "ui/login.cslayout",
                    layout_with(&["panel_account/account", "world_list"]),
                ),
                ("ui/select_1.cslayout", layout_with(SELECT_CONTROLS)),
            ],
        );
        assert_eq!(
            found,
            [
                "ui/login.cslayout: TST-041 way in: window login: role password (path panel_account/password) did \
                 not resolve, for nations 1, 2 (Q-2194)",
                "profile/ui/windows.toml: TST-041 way in: window character_select: missing layout for nation 2",
                "profile/ui/windows.toml: TST-041 way in: window character_create: missing window registry entry, \
                 for every nation",
            ],
        );
        assert_eq!(
            errors(&profile(&[]), "[hp_bar]\nlayout = 'ui/hp.cslayout'\n", &[]),
            Vec::<String>::new()
        );
    }

    /// The registry of an older front end (MAP-198A, a 1.264-shaped release): every window registered with
    /// `form = "older"`, select and create by nation.
    const OLDER_WINDOWS: &str = "[login]\nlayout = 'ui/login.cslayout'\nform = 'older'\n\
        [character_select]\nlayout = { 1 = 'ui/select_1.cslayout', 2 = 'ui/select_2.cslayout' }\nform = 'older'\n\
        [character_create]\nlayout = { 1 = 'ui/create_1.cslayout', 2 = 'ui/create_2.cslayout' }\nform = 'older'\n";

    /// The screens mapping of the older windows: the select bar's roles and the create groups mapped to no
    /// control, the create roles mapped to the older layout's flat ids.
    const OLDER_SCREENS: &str = "[character_select]\nstart = ''\ncreate = ''\nclass = ''\nlevel = ''\n\
        [character_create]\nrace_group = ''\nclass_group = ''\nname_group = ''\nname = 'edit_name'\n\
        create = 'btn_ok'\n'race_button.{race}' = 'btn_race_{race}'\n'class_button.{slot}' = 'btn_class_{slot}'\n";

    /// The older front end's layouts: an empty select window, and per nation a create window with its own race
    /// button, class button 1, the name entry and confirm, less the controls named in `without`.
    fn older_layouts(without: &[&str]) -> Vec<(&'static str, String)> {
        let create = |race: &'static str| {
            let controls: Vec<&str> = ["edit_name", "btn_ok", race, "btn_class_1"]
                .into_iter()
                .filter(|id| !without.contains(id))
                .collect();
            layout_with(&controls)
        };
        vec![
            ("ui/login.cslayout", layout_with(LOGIN_CONTROLS)),
            ("ui/select_1.cslayout", layout_with(&[])),
            ("ui/select_2.cslayout", layout_with(&[])),
            ("ui/create_1.cslayout", create("btn_race_1")),
            ("ui/create_2.cslayout", create("btn_race_2")),
        ]
    }

    fn older_profile(select_or_create: bool) -> Profile {
        let front = format!("[select]\nselect_or_create = {select_or_create}\n");
        profile(&[(front::SCREENS_FILE, OLDER_SCREENS), (front::FRONT_FILE, &front)])
    }

    /// TST-041, MAP-198A (Q-2195, Q-2196): a 1.264-shaped release, every front-end window `form = "older"`, with
    /// `select_or_create`, no select scene, and a create window with the name entry, confirm and a race and class
    /// button, has a way in, though the current form's select roles and create groups are all turned off.
    #[test]
    fn q2196_tst_041_an_older_front_end_without_select_scenes_passes() {
        assert_eq!(
            errors(&older_profile(true), OLDER_WINDOWS, &older_layouts(&[])),
            Vec::<String>::new()
        );
    }

    /// TST-041 (Q-2195): an older select window in a profile without `select_or_create` has no way to start, an
    /// error naming the window and `start`; so is an older create window with no class button resolving.
    #[test]
    fn q2195_tst_041_an_older_select_without_select_or_create_fails() {
        let found = errors(
            &older_profile(false),
            OLDER_WINDOWS,
            &older_layouts(&["btn_class_1"]),
        );
        assert_eq!(
            found,
            [
                "profile/front/front.toml: TST-041 way in: window character_select (older form): role start has no \
                 way in: front.select.select_or_create is not true, for nations 1, 2 (Q-2195)",
                "ui/create_1.cslayout: TST-041 way in: window character_create (older form): role class_button.* did \
                 not resolve for any of the nation's indices (1), for nation 1 (Q-2195)",
                "ui/create_2.cslayout: TST-041 way in: window character_create (older form): role class_button.* did \
                 not resolve for any of the nation's indices (1), for nation 2 (Q-2195)",
            ],
        );
    }

    /// TST-041 (Q-2196): `start_region` is required only where the nation has a select scene: nation 1's scene has
    /// one, nation 2's has none, so only nation 2 is named; a nation without a scene passes (the test above).
    #[test]
    fn q2196_tst_041_an_older_select_scene_without_start_region_fails() {
        let mut nations = two_nations();
        for (id, region) in [(1, true), (2, false)] {
            if let Some(nation) = nations.get_mut(&id) {
                nation.scene = Some((format!("profile/front/scenes/select_{id}.toml"), region));
            }
        }
        let found = errors_for(&older_profile(true), OLDER_WINDOWS, &older_layouts(&[]), &nations);
        assert_eq!(
            found,
            [
                "profile/front/scenes/select_2.toml: TST-041 way in: window character_select (older form): role start \
              has no way in: the nation's select scene has no start_region, for nation 2 (Q-2195)"
            ],
        );
    }

    /// TST-041 (Q-2195): `select_or_create` never puts a window in the older form: a current-form create window
    /// missing its groups fails with it set, though the select bar's `start` is not required (GST-104A).
    #[test]
    fn q2195_tst_041_a_current_create_missing_its_groups_fails_with_select_or_create() {
        let profile = profile(&[(front::FRONT_FILE, "[select]\nselect_or_create = true\n")]);
        let mut layouts = layouts(&["create", "info_class", "info_level"]);
        layouts[3].1 = layout_with(&["races", "name"]);
        let found = errors(&profile, WINDOWS, &layouts);
        assert_eq!(
            found,
            [
                "ui/create_1.cslayout: TST-041 way in: window character_create: role class_group (path classes) did \
              not resolve, for nation 1 (Q-2194)"
            ],
        );
    }
}
