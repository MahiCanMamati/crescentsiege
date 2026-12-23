//! Typed skill table views read the rows the build wrote (SKS-002, SKS-004, SKS-006, SKS-007, SKS-031).

#![allow(clippy::unwrap_used)]

use super::*;
use crate::zone::skills::statuses::StatusEffects;

fn tables(entries: &[(&str, &str)]) -> BTreeMap<String, Arc<Table>> {
    entries
        .iter()
        .map(|(name, rows)| ((*name).to_owned(), test_table(name, rows)))
        .collect()
}

#[test]
fn sks_002_effects_are_found_by_skill_and_order_and_listed_in_order() {
    let effects = SkillEffects::bind(test_table(
        SKILL_EFFECTS,
        "[[row]]\nskill=7\norder=1\nkind='spell'\namount=11\n\
         [[row]]\nskill=7\norder=0\nkind='spell'\namount=10\n\
         [[row]]\nskill=8\norder=0\nkind='spell'\namount=20\n",
    ))
    .unwrap();
    let second = effects.get(7, 1).unwrap();
    assert_eq!((second.skill, second.order, second.amount), (7, 1, 11));
    assert_eq!(effects.get(8, 0).unwrap().amount, 20);
    assert!(effects.get(7, 2).is_none());
    assert!(effects.get(9, 0).is_none());
    let listed: Vec<_> = effects
        .for_skill(7)
        .map(|effect| (effect.order, effect.amount))
        .collect();
    assert_eq!(listed, [(0, 10), (1, 11)]);
    assert_eq!(effects.for_skill(9).count(), 0);
}

#[test]
fn sks_002_status_mods_keep_value_add_percent_and_override() {
    let effects = SkillEffects::bind(test_table(
        SKILL_EFFECTS,
        "[[row]]\nskill=7\norder=0\nkind='status'\nstatus=1\n\
         mods=[{value='attack', add=-5, percent=125}, {value='move_speed', add=0, percent=50, override=true}]\n\
         [[row]]\nskill=7\norder=1\nkind='spell'\n",
    ))
    .unwrap();
    let mods: Vec<_> = effects.get(7, 0).unwrap().mods().collect();
    assert_eq!(
        mods,
        [
            StatusMod {
                value: "attack",
                add: -5,
                percent: 125,
                overrides: false
            },
            StatusMod {
                value: "move_speed",
                add: 0,
                percent: 50,
                overrides: true
            },
        ]
    );
    assert_eq!(effects.get(7, 1).unwrap().mods().count(), 0);
}

#[test]
fn sks_004_status_slot_defaults_to_the_id_and_keys_find_statuses() {
    let loaded = SkillTables::load(
        &tables(&[(
            STATUSES,
            "[[row]]\nid=3\nkey='slow'\n\
             [[row]]\nid=4\nkey='freeze'\nslot=3\nrepeat='refuse_same_kind'\n",
        )]),
        &mut Vec::new(),
    );
    let slow = loaded.status(3).unwrap();
    assert_eq!((slow.key, slow.slot()), ("slow", 3));
    assert_eq!(loaded.status(4).unwrap().slot(), 3);
    assert_eq!(loaded.status(4).unwrap().repeat, StatusRepeat::RefuseSameKind);
    assert!(loaded.status(5).is_none());
    assert_eq!(loaded.status_by_key("freeze"), Some(4));
    assert_eq!(loaded.status_by_key("slow"), Some(3));
    assert_eq!(loaded.status_by_key("haste"), None);
    assert_eq!(SkillTables::default().status_by_key("slow"), None);
}

#[test]
fn sks_004_status_repeat_names_and_state_symbols_match_the_schema() {
    assert_eq!(StatusRepeat::from_name("refuse"), Some(StatusRepeat::Refuse));
    assert_eq!(
        StatusRepeat::from_name("keep_stronger"),
        Some(StatusRepeat::KeepStronger)
    );
    assert_eq!(StatusRepeat::from_name("replaced"), None);
    assert_eq!(StatusRepeat::from_name(""), None);
    let effects = StatusEffects {
        states: vec![StatusState::Rooted, StatusState::BlocksStealth],
        ..StatusEffects::default()
    };
    assert_eq!(
        effects.state_value(),
        cs_script::Value::flags(&["rooted", "blocks_stealth"])
    );
    assert_eq!(StatusState::Stunned.symbol(), "stunned");
}

#[test]
fn sks_006_sks_007_pages_and_class_changes_are_found_by_key() {
    let loaded = SkillTables::load(
        &tables(&[
            (SKILL_PAGES, "[[row]]\nid=2\nkey='second'\nmax=40\n"),
            (
                CLASS_CHANGES,
                "[[row]]\nfrom=1\nto=5\nlevel=10\nmoney=300\n\
                 [[row]]\nfrom=1\nto=6\nlevel=20\n\
                 [[row]]\nfrom=2\nto=7\nlevel=30\n",
            ),
        ]),
        &mut Vec::new(),
    );
    let page = loaded.page(2).unwrap();
    assert_eq!((page.key, page.max), ("second", 40));
    assert!(loaded.page(1).is_none());
    let changes = loaded.class_changes.as_ref().unwrap();
    let change = changes.get(1, 5).unwrap();
    assert_eq!(
        (change.from, change.to, change.level, change.money),
        (1, 5, 10, 300)
    );
    assert!(changes.get(1, 7).is_none());
    let targets: Vec<_> = changes
        .from_class(1)
        .map(|change| (change.to, change.level))
        .collect();
    assert_eq!(targets, [(5, 10), (6, 20)]);
    assert_eq!(changes.from_class(3).count(), 0);
}

#[test]
fn sks_031_load_binds_every_table_and_lists_background_locking_skills() {
    let mut problems = Vec::new();
    let loaded = SkillTables::load(
        &tables(&[
            (
                SKILLS,
                "[[row]]\nid=1\nname='skill.a'\nflags=['locks_background']\ncooldown_group=4\n\
                 [[row]]\nid=2\nname='skill.b'\n\
                 [[row]]\nid=3\nname='skill.c'\nflags=['locks_background']\n",
            ),
            (SKILL_EFFECTS, "[[row]]\nskill=1\norder=0\nkind='spell'\n"),
            (STATUSES, "[[row]]\nid=1\nkey='daze'\n"),
            (SKILL_TREES, "[[row]]\nid=1\nlabel='tree.a'\n"),
            (SKILL_PAGES, "[[row]]\nid=1\nkey='first'\n"),
            (CLASS_CHANGES, "[[row]]\nfrom=1\nto=2\n"),
        ]),
        &mut problems,
    );
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(loaded.skills.as_ref().map(Skills::len), Some(3));
    assert!(loaded.effects.is_some() && loaded.statuses.is_some() && loaded.trees.is_some());
    assert!(loaded.pages.is_some() && loaded.class_changes.is_some());
    assert_eq!(loaded.locks_background, [(1, 4), (3, 0)]);
}
