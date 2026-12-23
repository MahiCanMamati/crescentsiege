//! Rule views and default rules read the live state they describe (WLD-110, WLD-111).

#![allow(clippy::unwrap_used)]

use super::*;

fn field(fields: &[(&'static str, Value)], name: &str) -> Value {
    fields
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.clone())
        .unwrap()
}

#[test]
fn wld_110_party_flags_follow_their_own_state_bits() {
    for (bits, in_party, leader) in [
        (0, false, false),
        (IN_PARTY, true, false),
        (PARTY_LEADER, false, true),
        (IN_PARTY | PARTY_LEADER, true, true),
        (PROTECTED | SITTING, false, false),
    ] {
        let fields = player_fields(None, None, None, None, None, None, bits);
        assert_eq!(field(&fields, "in_party"), Value::Bool(in_party), "{bits:#x}");
        assert_eq!(field(&fields, "party_leader"), Value::Bool(leader), "{bits:#x}");
    }
}

fn npc_state() -> EntityRuleState {
    EntityRuleState {
        id: 40,
        kind: "monster",
        nation: 0,
        gm: 0,
        protected: false,
        posture: "standing",
        position: [1.0, 0.0, 2.0],
        vitals: Vitals {
            hp: 80,
            hp_max: 100,
            mp: 5,
            mp_max: 10,
        },
    }
}

fn npc_template() -> Value {
    Value::View(View::new([
        ("attack", Value::Int(12)),
        ("defence", Value::Int(8)),
        ("hit", Value::Int(50)),
        ("key", Value::str("monster.test")),
    ]))
}

fn modifier(value: &str, add: i32) -> crate::zone::skills::statuses::Modifier {
    crate::zone::skills::statuses::Modifier {
        value: value.to_owned(),
        add,
        percent: 100,
        overrides: false,
    }
}

#[test]
fn sks_057_npc_views_adjust_only_the_values_their_modifiers_name() {
    let effects = crate::zone::skills::statuses::StatusEffects {
        modifiers: vec![modifier("base.attack", 3), modifier("defence", -2)],
        ..Default::default()
    };
    let view = npc_state()
        .npc(3, 9, npc_template(), State::Standing, &effects, None)
        .value();
    assert_eq!(
        view.field("stats"),
        Some(Value::Map(BTreeMap::from([
            ("attack".to_owned(), Value::Real(15.0)),
            ("defence".to_owned(), Value::Real(6.0)),
            ("hit".to_owned(), Value::Int(50)),
        ])))
    );
    let template = view.field("template").unwrap();
    assert_eq!(template.field("attack"), Some(Value::Real(15.0)));
    assert_eq!(template.field("hit"), Some(Value::Int(50)));
    assert_eq!(template.field("key"), Some(Value::str("monster.test")));
    assert_eq!(
        view.field("base_values")
            .and_then(|values| values.field("attack")),
        Some(Value::Int(12))
    );
}

pub(super) fn rules_from(chunk: &str) -> Rules {
    use cs_profile::{MemorySource, Profile, ProfileSchema};
    use cs_script::{CompiledTables, ScriptConfig, Side, profile::RuleLoader};
    let source = MemorySource::new()
        .with(
            "profile/profile.toml",
            "name = 'test'\nversion = '1.0.0'\nprofile_api = '3.0'\n",
        )
        .with("profile/rules/checks.luau", chunk);
    let mut loader = RuleLoader::new(Side::Server);
    Profile::load_with_rule_exports(
        &source,
        &ProfileSchema::new(),
        &cs_profile::EngineTables::new(),
        |profile, path, bytes| loader.exports(profile, path, bytes),
    )
    .unwrap();
    Rules::new(&RuleSource::new(
        ScriptConfig::default(),
        Arc::new(CompiledTables::new()),
        loader.take_chunks(),
    ))
    .unwrap()
}

fn input(base_stats: &BTreeMap<String, Value>) -> CharacterRuleInput<'_> {
    CharacterRuleInput {
        name: "Viewer",
        money: 0,
        bag_free: None,
        character_id: None,
        race: 1,
        class: 20,
        level: 7,
        zone: 2,
        hp: None,
        base_stats,
        skill_points: None,
        quests: None,
        form: None,
        state_bits: 0,
        equipment: BTreeMap::new(),
    }
}

#[test]
fn wld_111_level_rewards_returns_the_rule_output() {
    let rules = rules_from(
        "return { level_rewards = function(c, level) return { stat_points = level + c.level, skill_points = 2 } end }",
    );
    let base = BTreeMap::new();
    let output = rules
        .level_rewards(&input(&base).for_derivation(), 9, &Rng::seeded(1))
        .unwrap()
        .unwrap();
    assert_eq!(output.field("stat_points"), Some(Value::Int(16)));
    assert_eq!(output.field("skill_points"), Some(Value::Int(2)));
}

fn test_character() -> cs_storage::Character {
    cs_storage::Character {
        id: CharId(5),
        account_id: None,
        world: 1,
        slot: None,
        name: "Viewer".into(),
        nation: 2,
        race: 1,
        class: 1,
        appearance: Vec::new(),
        state: cs_storage::CharacterState::default(),
        deleted_at: None,
        created_at: 0,
        last_saved_at: 0,
        storage_serial_conflicts: Vec::new(),
        blocked_characters: Vec::new(),
    }
}

fn test_spawn(state: u32) -> cs_proto::EntitySpawn {
    cs_proto::EntitySpawn {
        id: 12,
        kind: cs_proto::EntityKind::Player,
        template: 0,
        name: "Viewer".into(),
        position: [4.0, 0.0, 6.0],
        heading: 0.0,
        nation: 2,
        level: 1,
        hp_pct: 100,
        state,
        appearance: Vec::new(),
        equipment: Vec::new(),
        zone_object: None,
        form: None,
        player: None,
        wear: None,
        social: None,
        standing: None,
        companion: None,
        reach_radius: None,
        arrival: None,
        npc_type: None,
    }
}

fn player_stats() -> PlayerRuleStats {
    PlayerRuleStats {
        inventory_profile: None,
        hp_max: 100,
        mp_max: 50,
        attack_interval: 1.5,
        attack_centre_limit: 0.0,
        attack_reach: 2.0,
        base: BTreeMap::new(),
        derived: BTreeMap::new(),
        equipment: BTreeMap::new(),
        base_values: BTreeMap::new(),
        statuses: Vec::new(),
        states: Value::flags(&[]),
        clan_ranking: 0,
    }
}

#[test]
fn wld_110_player_views_are_protected_only_with_the_protected_bit() {
    let character = test_character();
    for (bits, protected) in [
        (0, false),
        (SITTING, false),
        (PROTECTED, true),
        (PROTECTED | SITTING, true),
    ] {
        let view = player_view(
            &character,
            &test_spawn(bits),
            &player_stats(),
            cs_storage::GmLevel::Player,
            "standing",
        )
        .value();
        assert_eq!(view.field("protected"), Some(Value::Bool(protected)), "{bits:#x}");
        assert_eq!(view.field("nation"), Some(Value::Int(2)));
    }
}

#[test]
fn q_1626_signed_cells_reach_rules_only_within_the_exact_integer_range() {
    for value in [0, -5, 7, MAX_SAFE_INTEGER, -MAX_SAFE_INTEGER] {
        assert_eq!(cell_value(Cell::Int(value)), Some(Value::Int(value)), "{value}");
    }
    for value in [MAX_SAFE_INTEGER + 1, -MAX_SAFE_INTEGER - 1, i64::MAX, i64::MIN] {
        assert_eq!(cell_value(Cell::Int(value)), None, "{value}");
    }
    let edge = MAX_SAFE_INTEGER as u64;
    assert_eq!(cell_value(Cell::UInt(edge)), Some(Value::Int(MAX_SAFE_INTEGER)));
    assert_eq!(cell_value(Cell::UInt(3)), Some(Value::Int(3)));
    assert_eq!(cell_value(Cell::UInt(edge + 1)), None);
}

#[test]
fn wld_111_awards_beyond_the_exact_bound_never_reach_or_disable_the_rule() {
    let rules = rules_from("return { experience_gain = function(_, amount) return amount - 1 end }");
    let base = BTreeMap::new();
    let view = || input(&base).for_derivation();
    let beyond = MAX_SAFE_INTEGER as u64;
    for _ in 0..cs_script::DEFAULT_DISABLE_AFTER + 2 {
        assert_eq!(rules.experience_gain(beyond, view), beyond);
    }
    assert_eq!(rules.experience_gain(10, view), 9);
}

#[test]
fn arch_055_a_name_outside_the_registry_is_no_call() {
    let rules = rules_from("return { experience_gain = function(_, amount) return amount end }");
    assert!(matches!(rules.call_registered("no_such_rule", &[]), Ok(None)));
    let base = BTreeMap::new();
    let args = [input(&base).for_derivation().into_value(), Value::Int(5)];
    assert!(matches!(
        rules.call_registered("experience_gain", &args),
        Ok(Some(Value::Int(5)))
    ));
}

#[test]
fn fms_050_companion_views_override_strike_stats_and_resists_unless_empty() {
    let effects = crate::zone::skills::statuses::StatusEffects::default();
    let resisting = crate::zone::familiars::Companion::for_view_tests("Pip", 30, 20, vec![2, 4]);
    let view = npc_state()
        .npc(3, 9, npc_template(), State::Standing, &effects, Some(&resisting))
        .value();
    assert_eq!(view.field("name"), Some(Value::str("Pip")));
    assert_eq!(
        view.field("resists"),
        Some(Value::List(vec![Value::Int(2), Value::Int(4)]))
    );
    let stats = view.field("stats").unwrap();
    assert_eq!(stats.field("attack"), Some(Value::Int(30)));
    assert_eq!(stats.field("defence"), Some(Value::Int(20)));
    assert_eq!(stats.field("hit"), Some(Value::Int(50)));
    let plain = crate::zone::familiars::Companion::for_view_tests("Pip", 30, 20, Vec::new());
    let view = npc_state()
        .npc(3, 9, npc_template(), State::Standing, &effects, Some(&plain))
        .value();
    assert_eq!(view.field("resists"), None);
    let view = npc_state()
        .npc(3, 9, npc_template(), State::Standing, &effects, None)
        .value();
    assert_eq!(view.field("resists"), None);
    assert_eq!(view.field("name"), Some(Value::Nil));
}

fn world_default(name: &str) -> DefaultRule {
    let mut signatures = cs_script::profile::engine_signatures().unwrap();
    install_world_defaults(&mut signatures, 30.0);
    signatures
        .into_iter()
        .find(|signature| signature.name == name)
        .unwrap()
        .default
}

#[test]
fn wld_111_npc_heal_default_is_a_tenth_of_the_target_maximum() {
    let heal = world_default("npc_heal");
    let target = |hp_max| Value::record([("hp_max", Value::Int(hp_max))]);
    assert_eq!(heal.call(&[Value::Nil, target(75)]), Value::Int(7));
    assert_eq!(heal.call(&[Value::Nil, target(1000)]), Value::Int(100));
    assert_eq!(heal.call(&[Value::Nil, target(9)]), Value::Int(0));
    assert_eq!(heal.call(&[Value::Nil]), Value::Int(0));
}

fn item_default(name: &str, tables: &dyn cs_script::TableSource) -> DefaultRule {
    let mut signatures = cs_script::profile::engine_signatures().unwrap();
    install_item_defaults(&mut signatures, tables, 500, &BTreeMap::new());
    signatures
        .into_iter()
        .find(|signature| signature.name == name)
        .unwrap()
        .default
}

#[test]
fn itm_041_derive_stats_default_reads_the_hands_by_their_slot_roles() {
    use cs_profile::engine::items::EQUIPMENT_SLOTS;
    let slots = crate::data::skills::test_table(
        EQUIPMENT_SLOTS,
        "[[row]]\nid=2\nkey='chest'\n\
         [[row]]\nid=6\nkey='main'\nrole='right_hand'\n\
         [[row]]\nid=8\nkey='off'\nrole='left_hand'\n",
    );
    let tables = cs_script::CompiledTables::new().with(EQUIPMENT_SLOTS, Arc::try_unwrap(slots).unwrap());
    let derive = item_default("derive_stats", &tables);
    let base = BTreeMap::new();
    let mut character = input(&base);
    character.equipment = BTreeMap::from([
        (
            "main".to_owned(),
            Value::record([("attack_interval", Value::Real(2.5)), ("attack", Value::Int(4))]),
        ),
        (
            "off".to_owned(),
            Value::record([
                ("reach", Value::Real(3.0)),
                ("blocks", Value::List(vec![Value::Int(6)])),
            ]),
        ),
        (
            "chest".to_owned(),
            Value::record([("attack_interval", Value::Real(7.0)), ("reach", Value::Real(9.0))]),
        ),
    ]);
    let output = derive.call(&[character.for_derivation().into_value()]);
    assert_eq!(
        output.field("attack_interval"),
        Some(Value::Real(2.5)),
        "{output:?}"
    );
    assert_eq!(output.field("attack_reach"), Some(Value::Real(3.0)), "{output:?}");
    // Values of 0 are not taken: the neutral interval stays and the reach falls to the blocking left hand.
    let neutral = derive.call(&[input(&base).for_derivation().into_value()]);
    character.equipment.insert(
        "main".to_owned(),
        Value::record([("attack_interval", Value::Real(0.0)), ("reach", Value::Real(0.0))]),
    );
    let output = derive.call(&[character.for_derivation().into_value()]);
    assert_eq!(
        output.field("attack_interval"),
        neutral.field("attack_interval"),
        "{output:?}"
    );
    assert_ne!(neutral.field("attack_interval"), Some(Value::Real(0.1)));
    assert_eq!(output.field("attack_reach"), Some(Value::Real(3.0)), "{output:?}");
}

#[test]
fn isv_140_can_use_default_checks_race_class_and_level_bounds() {
    let can_use = item_default("can_use", &cs_script::NoTables);
    let character = Value::record([
        ("level", Value::Int(5)),
        ("race", Value::Int(1)),
        ("class", Value::Int(2)),
    ]);
    let ints = |values: &[i64]| Value::List(values.iter().map(|&n| Value::Int(n)).collect());
    let item = |fields: &[(&'static str, Value)]| {
        let mut record = BTreeMap::from([("races", ints(&[])), ("classes", ints(&[]))]);
        record.extend(fields.iter().cloned());
        Value::record(record)
    };
    for (item, allowed) in [
        (item(&[]), true),
        (item(&[("level_min", Value::Int(5))]), true),
        (item(&[("level_min", Value::Int(6))]), false),
        (item(&[("level_max", Value::Int(0))]), true),
        (item(&[("level_max", Value::Int(5))]), true),
        (item(&[("level_max", Value::Int(4))]), false),
        (item(&[("races", ints(&[3, 1]))]), true),
        (item(&[("races", ints(&[3]))]), false),
        (item(&[("classes", ints(&[4, 2]))]), true),
        (item(&[("classes", ints(&[4]))]), false),
        (Value::record([("classes", ints(&[]))]), false),
    ] {
        let expected = Value::enum_name(if allowed { "ok" } else { "requirements" });
        assert_eq!(
            can_use.call(&[character.clone(), item.clone(), Value::Int(1)]),
            expected,
            "{item:?}"
        );
    }
    assert_eq!(
        can_use.call(&[character, item(&[])]),
        Value::enum_name("requirements")
    );
}

#[test]
fn isv_140_carry_capacity_default_is_the_configured_capacity() {
    let capacity = item_default("carry_capacity", &cs_script::NoTables);
    assert_eq!(capacity.call(&[Value::Nil]), Value::Int(500));
}

fn victim(experience: i64) -> Value {
    Value::record([(
        "template",
        Value::record([("experience", Value::Int(experience))]),
    )])
}

fn award(player: i64, amount: i64) -> Value {
    Value::record([("player", Value::Int(player)), ("amount", Value::Int(amount))])
}

#[test]
fn nqs_140_experience_default_shares_by_damage_and_splits_parties_by_level() {
    let experience = world_default("experience");
    let solo = |id: i64, damage: i64| Value::record([("id", Value::Int(id)), ("damage", Value::Int(damage))]);
    let member = |id: i64, level: i64, online: bool, distance: f64| {
        Value::record([
            ("id", Value::Int(id)),
            ("level", Value::Int(level)),
            ("online", Value::Bool(online)),
            ("alive", Value::Bool(true)),
            ("same_zone", Value::Bool(true)),
            ("distance", Value::Real(distance)),
        ])
    };
    let entries = Value::List(vec![
        solo(1, 10),
        Value::record([("party", Value::Int(7)), ("damage", Value::Int(20))]),
        solo(9, 0),
    ]);
    let parties = Value::List(vec![Value::record([
        ("id", Value::Int(7)),
        (
            "members",
            Value::List(vec![
                member(2, 10, true, 1.0),
                member(3, 30, true, 5.0),
                member(4, 50, false, 1.0),
                member(5, 50, true, 30.5),
                member(6, 0, true, 1.0),
                member(8, 20, true, 30.0),
            ]),
        ),
    ])]);
    // 100 x 10 / 30 and 100 x 20 / 30 round up to 34 and 67; 67 splits by level 10 : 30 : 20, each rounded up.
    assert_eq!(
        experience.call(&[victim(100), Value::Int(30), entries, parties]),
        Value::List(vec![award(1, 34), award(2, 12), award(3, 34), award(8, 23)])
    );
    let one = Value::List(vec![solo(1, 5)]);
    let none = Value::List(Vec::new());
    assert_eq!(
        experience.call(&[victim(100), Value::Int(0), one.clone(), none.clone()]),
        none
    );
    assert_eq!(
        experience.call(&[victim(0), Value::Int(5), one.clone(), none.clone()]),
        none
    );
    assert_eq!(
        experience.call(&[victim(-3), Value::Int(5), one.clone(), none.clone()]),
        none
    );
    assert_eq!(
        experience.call(&[victim(1 << 60), Value::Int(5), one.clone(), none.clone()]),
        Value::List(vec![award(1, MAX_SAFE_INTEGER - 1)])
    );
    assert_eq!(experience.call(&[victim(100), Value::Int(5), one]), none);
}

fn transfer_default(name: &str, tables: &dyn cs_script::TableSource, cross_nation: bool) -> DefaultRule {
    let mut signatures = cs_script::profile::engine_signatures().unwrap();
    install_transfer_defaults(&mut signatures, tables, 40, cross_nation);
    signatures
        .into_iter()
        .find(|signature| signature.name == name)
        .unwrap()
        .default
}

#[test]
fn isv_140_trade_allowed_default_follows_nation_and_the_zone_flag() {
    use cs_profile::engine::zone::ZONES;
    let zones = crate::data::skills::test_table(
        ZONES,
        "[[row]]\nid=3\nname='a'\nlabel='a'\nzone='z/a.cszone'\nenvironment='e/a.csenv'\ntrade_other_nations=true\n\
         [[row]]\nid=4\nname='b'\nlabel='b'\nzone='z/a.cszone'\nenvironment='e/a.csenv'\n",
    );
    let tables = cs_script::CompiledTables::new().with(ZONES, Arc::try_unwrap(zones).unwrap());
    let player =
        |nation: i64, zone: i64| Value::record([("nation", Value::Int(nation)), ("zone", Value::Int(zone))]);
    let allowed = |cross_nation: bool, a: Value, b: Value| {
        transfer_default("trade_allowed", &tables, cross_nation).call(&[a, b])
    };
    assert_eq!(allowed(false, player(1, 4), player(1, 4)), Value::Bool(true));
    assert_eq!(allowed(false, player(1, 4), player(2, 4)), Value::Bool(false));
    assert_eq!(allowed(false, player(1, 3), player(2, 4)), Value::Bool(true));
    assert_eq!(allowed(false, player(1, 4), player(2, 3)), Value::Bool(true));
    assert_eq!(allowed(false, player(1, 9), player(2, 9)), Value::Bool(false));
    assert_eq!(allowed(true, player(1, 4), player(2, 4)), Value::Bool(true));
    assert_eq!(
        transfer_default("trade_allowed", &cs_script::NoTables, false).call(&[player(1, 3), player(2, 3)]),
        Value::Bool(false)
    );
    assert_eq!(
        transfer_default("trade_allowed", &tables, true).call(&[player(1, 4)]),
        Value::Bool(false)
    );
}

#[test]
fn itm_040_can_equip_default_needs_the_slot_and_each_required_base_stat() {
    let requirements = BTreeMap::from([("strength".to_owned(), "need_strength".to_owned())]);
    let character = Value::record([
        ("level", Value::Int(5)),
        ("race", Value::Int(1)),
        ("class", Value::Int(2)),
        ("base_stats", Value::record([("strength", Value::Int(10))])),
    ]);
    let ints = |values: &[i64]| Value::List(values.iter().map(|&n| Value::Int(n)).collect());
    let item = |slots: &[i64], need: Option<i64>| {
        let mut record = BTreeMap::from([
            ("races", ints(&[])),
            ("classes", ints(&[])),
            ("slots", ints(slots)),
        ]);
        if let Some(need) = need {
            record.insert("need_strength", Value::Int(need));
        }
        Value::record(record)
    };
    for (item, slot, allowed) in [
        (item(&[1, 4], None), 4, true),
        (item(&[1, 4], Some(10)), 1, true),
        (item(&[1, 4], Some(11)), 1, false),
        (item(&[1], Some(3)), 2, false),
        (item(&[], None), 1, false),
    ] {
        assert_eq!(
            default_can_equip(
                &[character.clone(), item.clone(), Value::Int(slot)],
                &requirements
            ),
            Value::Bool(allowed),
            "{item:?} {slot}"
        );
    }
    assert_eq!(
        default_can_equip(&[character, item(&[1], None)], &requirements),
        Value::Bool(false)
    );
}

#[test]
fn wld_110_an_entity_view_is_rebuilt_only_from_a_view_value() {
    let view = Value::View(View::new([
        ("id", Value::Int(40)),
        ("kind", Value::enum_name("monster")),
    ]));
    assert_eq!(
        EntityView::from_value(view.clone()).map(|entity| entity.value()),
        Some(view)
    );
    assert!(EntityView::from_value(Value::record([("id", Value::Int(40))])).is_none());
    assert!(EntityView::from_value(Value::Nil).is_none());
}

#[test]
fn war_086_report_authority_default_is_gm_level_two_or_the_ruler() {
    let authority = world_default("report_authority");
    let character =
        |gm: i64, ruler: bool| Value::record([("gm", Value::Int(gm)), ("is_ruler", Value::Bool(ruler))]);
    for (gm, ruler, allowed) in [
        (0, false, false),
        (1, false, false),
        (2, false, true),
        (3, false, true),
        (0, true, true),
    ] {
        assert_eq!(
            authority.call(&[character(gm, ruler)]),
            Value::Bool(allowed),
            "{gm} {ruler}"
        );
    }
    assert_eq!(authority.call(&[]), Value::Bool(false));
}

#[test]
fn wld_111_hit_chance_default_misses_a_tenth_and_criticals_a_twentieth() {
    let hit_chance = world_default("hit_chance");
    let mut seen = BTreeMap::new();
    for seed in 0..600 {
        let roll = Rng::seeded(seed).real();
        let expected = if roll < 0.1 {
            "miss"
        } else if roll < 0.15 {
            "critical"
        } else {
            "normal"
        };
        let args = [Value::Nil, Value::Nil, Value::Nil, Value::Rng(Rng::seeded(seed))];
        assert_eq!(
            hit_chance.call(&args),
            Value::enum_name(expected),
            "{seed} {roll}"
        );
        *seen.entry(expected).or_insert(0) += 1;
    }
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(hit_chance.call(&[]), Value::enum_name("normal"));
}

#[test]
fn wld_111_attack_result_damage_and_regen_defaults() {
    let result = world_default("attack_result");
    for (grade, kind) in [
        ("miss", "miss"),
        ("critical", "critical"),
        ("normal", "hit"),
        ("success", "hit"),
    ] {
        let args = [
            Value::Nil,
            Value::Nil,
            Value::Nil,
            Value::enum_name(grade),
            Value::Int(0),
        ];
        assert_eq!(result.call(&args), Value::enum_name(kind), "{grade}");
    }

    let damage = world_default("damage");
    let entity =
        |key: &str, value: i64| Value::record([("stats", Value::record([(key, Value::Int(value))]))]);
    let action = |grade: &str| Value::record([("grade", Value::enum_name(grade))]);
    let hp = |attacker: Value, target: Value, grade: &str| {
        damage
            .call(&[attacker, target, action(grade), Value::Nil])
            .field("hp")
    };
    assert_eq!(
        hp(entity("attack", 20), entity("defence", 10), "normal"),
        Some(Value::Int(15))
    );
    assert_eq!(
        hp(entity("attack", 20), entity("defence", 10), "critical"),
        Some(Value::Int(22))
    );
    assert_eq!(
        hp(entity("attack", 20), entity("defence", 10), "miss"),
        Some(Value::Int(0))
    );
    assert_eq!(
        hp(entity("attack", 2), entity("defence", 10), "normal"),
        Some(Value::Int(1))
    );
    let template = Value::record([("template", Value::record([("attack", Value::Int(30))]))]);
    assert_eq!(hp(template, entity("defence", 0), "normal"), Some(Value::Int(30)));
    assert_eq!(
        hp(entity("attack", 4_000_000_000), Value::Nil, "normal"),
        Some(Value::Int(1_000_000_000))
    );

    let regen = world_default("regen");
    let vitals = |hp_max: i64, mp_max: i64| {
        Value::record([("hp_max", Value::Int(hp_max)), ("mp_max", Value::Int(mp_max))])
    };
    let gained = regen.call(&[vitals(500, 20), Value::Nil]);
    assert_eq!(
        (gained.field("hp"), gained.field("mp")),
        (Some(Value::Int(10)), Some(Value::Int(1)))
    );
    let gained = regen.call(&[vitals(149, 0), Value::Nil]);
    assert_eq!(
        (gained.field("hp"), gained.field("mp")),
        (Some(Value::Int(2)), Some(Value::Int(1)))
    );
}

#[test]
fn sks_082_npc_action_default_rolls_the_special_skill_chance() {
    let action = world_default("npc_action");
    let npc = |chance: i64| {
        Value::record([(
            "template",
            Value::record([
                ("special_skill", Value::Int(9)),
                ("special_chance", Value::Int(chance)),
                ("special_delay", Value::Real(0.5)),
            ]),
        )])
    };
    let strike = Value::record([("kind", Value::enum_name("strike"))]);
    assert_eq!(
        action.call(&[npc(10_000), Value::Nil, Value::Rng(Rng::seeded(3))]),
        Value::record([
            ("kind", Value::enum_name("skill")),
            ("skill", Value::Int(9)),
            ("area", Value::Bool(false)),
            ("extra_delay", Value::Real(0.5)),
        ])
    );
    assert_eq!(
        action.call(&[npc(0), Value::Nil, Value::Rng(Rng::seeded(3))]),
        strike
    );
    let plain = Value::record([("template", Value::record([("level", Value::Int(3))]))]);
    assert_eq!(
        action.call(&[plain, Value::Nil, Value::Rng(Rng::seeded(3))]),
        strike
    );
    assert_eq!(action.call(&[npc(10_000), Value::Nil]), strike);
}
