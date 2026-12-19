#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use cs_formats::{
    strings::Catalog,
    table::{NoResolver, RowInput, Table, TableBuilder},
};
use cs_profile::{
    MANIFEST_ID, MemorySource,
    engine::{
        engine_tables,
        items::ItemProfile,
        items_ui::{Options, Rows},
        profile_schema,
    },
};
use cs_script::{HostOptions, ScriptHost, Side, profile::engine_signatures};

use super::*;
use crate::{
    items::{checks::CheckInputs, core::Player},
    session::messages::ItemProp,
};

/// The sold and repaired item: price 600, durability maximum 100.
pub(crate) const ITEM: u32 = 91;
/// The worn item, in equipment slot 2 (`badge`).
pub(crate) const BADGE: u32 = 92;
/// An item without a durability maximum.
pub(crate) const PLAIN: u32 = 93;
pub(crate) const WORN: u8 = 0;
pub(crate) const BAG: u8 = 1;

/// A synthetic item package, the client's own character values and an inventory copy: the bag (4 places) holds
/// two of [ITEM] at 40 durability in place 0, the worn `badge` slot holds [BADGE].
pub(crate) struct Fixture {
    pub profile: ItemProfile,
    pub tables: BTreeMap<String, Table>,
    pub catalog: Catalog,
    pub rows: Rows,
    pub player: Player,
    pub copy: Copy,
}

impl Fixture {
    /// The fixture with a client rule host loaded from `script` (none without one).
    pub(crate) fn new(script: Option<&str>) -> Self {
        let definitions = engine_tables().unwrap();
        let mut items = TableBuilder::new(definitions.get("items").unwrap());
        for (id, price, durability_max) in [(ITEM, 600_u64, 100_u32), (BADGE, 80, 50), (PLAIN, 600, 0)] {
            assert!(
                items.push_row(
                    RowInput::new(())
                        .with("id", id)
                        .with("name", "items.fixture")
                        .with("category", "armour")
                        .with("price", price)
                        .with("durability_max", durability_max)
                )
            );
        }
        let items = items.finish(&NoResolver).unwrap();
        let mut slots = TableBuilder::new(definitions.get("equipment_slots").unwrap());
        assert!(
            slots.push_row(
                RowInput::new(())
                    .with("id", 2u32)
                    .with("key", "badge")
                    .with("role", "other")
            )
        );
        let slots = slots.finish(&NoResolver).unwrap();
        let mut stats = TableBuilder::new(definitions.get("stats").unwrap());
        assert!(stats.push_row(RowInput::new(()).with("id", 4u32).with("key", "str")));
        let stats = stats.finish(&NoResolver).unwrap();
        let source = MemorySource::new()
            .with(
                MANIFEST_ID,
                "name='price-test'\nversion='1.0.0'\nprofile_api='3.0'",
            )
            .with("tables/items.cstbl", items.bytes())
            .with("tables/equipment_slots.cstbl", slots.bytes());
        let profile = ItemProfile::load(&source, &profile_schema().unwrap(), &definitions).unwrap();
        let tables = BTreeMap::from([
            (
                "items".to_owned(),
                profile.profile().tables().open("items", items.bytes()).unwrap(),
            ),
            (
                "equipment_slots".to_owned(),
                profile
                    .profile()
                    .tables()
                    .open("equipment_slots", slots.bytes())
                    .unwrap(),
            ),
            ("stats".to_owned(), Table::from_bytes(stats.bytes()).unwrap()),
        ]);
        let host = script.map(|script| {
            Arc::new(Mutex::new(
                ScriptHost::load(
                    &[("profile/rules/prices.luau", script)],
                    engine_signatures().unwrap(),
                    HostOptions::default().with_side(Side::Client),
                )
                .unwrap(),
            ))
        });
        let player = Player {
            level: 12,
            race: 1,
            class: 2,
            nation: 1,
            hp: 30,
            stats: BTreeMap::from([(4, 25)]),
            checks: CheckInputs {
                host,
                own: 7,
                hp_max: 40,
                mp: 5,
                mp_max: 10,
                zone: 3,
                name: "Fixture hero".into(),
                ..CheckInputs::default()
            },
            ..Player::default()
        };
        let copy = Copy {
            money: 5_000,
            money_known: true,
            areas: BTreeMap::from([(BAG, 4)]),
            slots: [
                ((BAG, 0), inst(19, ITEM, 2, 40)),
                ((WORN, 2), inst(18, BADGE, 1, 7)),
            ]
            .into(),
            ..Copy::default()
        };
        Self {
            rows: Rows::from_profile(profile.profile()),
            catalog: Catalog::new("en").unwrap(),
            profile,
            tables,
            player,
            copy,
        }
    }

    /// The item data, with `options` from [Options::from_profile] of this fixture's profile.
    pub(crate) fn data<'a>(&'a self, options: &'a Options<'a>) -> Data<'a> {
        Data {
            profile: self.profile.profile(),
            item_profile: Some(&self.profile),
            tables: &self.tables,
            catalog: &self.catalog,
            language: "en",
            player: &self.player,
            rows: &self.rows,
            options,
        }
    }

    pub(crate) fn host(&self) -> std::sync::MutexGuard<'_, ScriptHost> {
        self.player.checks.host.as_ref().unwrap().lock().unwrap()
    }
}

/// An instance with prop 7 at 3.
pub(crate) fn inst(serial: u64, item: u32, count: u32, durability: u32) -> ItemInst {
    ItemInst {
        serial,
        item,
        count,
        durability,
        state: 0,
        expires: None,
        props: vec![ItemProp { id: 7, value: 3 }],
    }
}

/// `sell_price` and `repair_price` rules that hold only for the server's inputs of the fixture: they fail (and the
/// client keeps the default) when any checked field is missing or differs.
pub(crate) const RULES: &str = r#"
local function check(c, item, inst)
    assert(c.kind == "player" and c.id == 7 and c.name == "Fixture hero" and c.level == 12)
    assert(c.race == 1 and c.class == 2 and c.nation == 1 and c.zone == 3 and c.hp == 30 and c.hp_max == 40)
    assert(c.money == 5000 and c.bag_free == 3 and c.stats.str == 25)
    assert(c.equipment.badge.id == 92 and c.equipment.badge.durability == 7)
    assert(item.id == 91 and item.price == 600 and item.durability_max == 100 and item.count == 2)
    assert(item.durability == 40 and item.props["7"] == 3)
    assert(inst.serial == 19 and inst.item == 91 and inst.count == 2 and inst.durability == 40)
    assert(inst.state == 0 and inst.expiry == nil and inst.props["7"] == 3)
end
return {
    sell_price = function(character, item, instance)
        check(character, item, instance)
        return item.price // 6
    end,
    repair_price = function(character, item, instance, price_percent)
        check(character, item, instance)
        return (item.durability_max - instance.durability) * price_percent // 10
    end,
}
"#;

const FAILING: &str = r#"
return {
    sell_price = function() error("broken price") end,
    repair_price = function() error("broken price") end,
}
"#;

// ISV-140 (Q-1965): the shop sale's unit price is the package's shared `sell_price`, run with the server's inputs;
// with no host, no `sell_price` in the package, or a failing rule it is the default `price ÷ shop.sell_divisor`.
#[test]
fn isv_140_sell_price_runs_the_shared_rule_with_the_server_inputs() {
    let item = inst(19, ITEM, 2, 40);
    for (case, script, expected) in [
        ("scripted", Some(RULES), 100),
        ("no host", None, 150),
        (
            "no sell_price",
            Some("return { repair_price = function() return 1 end }"),
            150,
        ),
        ("failing", Some(FAILING), 150),
    ] {
        let fixture = Fixture::new(script);
        let options = Options::from_profile(fixture.profile.profile());
        let data = fixture.data(&options);
        let prices = Prices {
            data: &data,
            copy: &fixture.copy,
        };
        assert_eq!(prices.sell(&item), expected, "{case}");
        if script.is_some() {
            let failures = u32::from(case == "failing");
            assert_eq!(fixture.host().consecutive_failures(SELL), failures, "{case}");
        }
    }
    // The default keeps its divisor key and its floor of 1 for a priced item.
    let fixture = Fixture::new(None);
    let options = Options::from_profile(fixture.profile.profile());
    let data = fixture.data(&options);
    assert_eq!(default_sell(data.profile, 3), 1);
    assert_eq!(default_sell(data.profile, 0), 0);
}

// ISV-140 (Q-1965): the repair price is the package's shared `repair_price` with the window's `price_percent`, run
// with the server's inputs; otherwise ISV-140's default. An item without a durability maximum has no price.
#[test]
fn isv_140_repair_price_runs_the_shared_rule_with_the_server_inputs() {
    let item = inst(19, ITEM, 2, 40);
    for (case, script, expected) in [
        // (100 - 40) × 50 // 10, where the default is ⌈600 × 60 ÷ 100 × 50 ÷ 100 ÷ 2⌉ = 90.
        ("scripted", Some(RULES), 300),
        ("no host", None, 90),
        (
            "no repair_price",
            Some("return { sell_price = function() return 1 end }"),
            90,
        ),
        ("failing", Some(FAILING), 90),
    ] {
        let fixture = Fixture::new(script);
        let options = Options::from_profile(fixture.profile.profile());
        let data = fixture.data(&options);
        let prices = Prices {
            data: &data,
            copy: &fixture.copy,
        };
        assert_eq!(prices.repair(&item, 50), Some(expected), "{case}");
        assert_eq!(prices.repair(&inst(20, PLAIN, 1, 0), 50), None, "{case}");
        if script.is_some() {
            let failures = u32::from(case == "failing");
            assert_eq!(fixture.host().consecutive_failures(REPAIR), failures, "{case}");
        }
    }
}

// ISV-140 (Q-2025): the repair price is signed. Above the maximum the default is negative, rounded toward zero
// (⌈600 × (100 − 133) ÷ 100 × 50 ÷ 100 ÷ 2⌉ = ⌈−49.5⌉ = −49), and a scripted rule's negative price is read as it is.
#[test]
fn isv_140_q2025_repair_price_is_negative_above_the_maximum() {
    let above = inst(19, ITEM, 2, 133);
    for (case, script, expected) in [
        ("no host", None, -49),
        (
            "scripted",
            Some(
                "return { repair_price = function(c, item, instance) return item.durability_max - instance.durability end }",
            ),
            -33,
        ),
    ] {
        let fixture = Fixture::new(script);
        let options = Options::from_profile(fixture.profile.profile());
        let data = fixture.data(&options);
        let prices = Prices {
            data: &data,
            copy: &fixture.copy,
        };
        assert_eq!(prices.repair(&above, 50), Some(expected), "{case}");
        if script.is_some() {
            assert_eq!(fixture.host().consecutive_failures(REPAIR), 0, "{case}");
        }
        // At the maximum the price is 0; below it, positive and rounded up.
        assert_eq!(default_repair(data.profile, 600, 100, 100, 50), Some(0));
        assert_eq!(default_repair(data.profile, 600, 100, 67, 50), Some(50));
    }
}

/// The fields of a view input.
fn fields(value: &Value) -> BTreeSet<String> {
    let Value::View(view) = value else {
        panic!("expected a view, got {value:?}")
    };
    view.fields().map(|(name, _)| name.to_owned()).collect()
}

// ISV-140 (Q-1965): the client's price inputs have the fields of the server's views, so one rule gives one price:
// `instance` is the server's `instance_view`, `item` its `item_view` (the item's columns with the instance values and
// flags), and `character` its inventory rule view less the fields the client does not hold, which rules read as nil.
#[test]
fn isv_140_price_inputs_have_the_fields_of_the_server_views() {
    let fixture = Fixture::new(None);
    let options = Options::from_profile(fixture.profile.profile());
    let data = fixture.data(&options);
    let prices = Prices {
        data: &data,
        copy: &fixture.copy,
    };
    let item = inst(19, ITEM, 2, 40);
    let view = data.item(ITEM).unwrap();
    let [character, combined, instance] = prices.inputs(view, &item);

    let names = |list: &[&str]| list.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(
        fields(&instance),
        names(&[
            "serial",
            "item",
            "count",
            "durability",
            "state",
            "expiry",
            "props"
        ])
    );
    let mut item_fields: BTreeSet<String> = view.columns().map(|(name, _)| name.to_owned()).collect();
    item_fields.extend(names(&[
        "id",
        "base",
        "variant",
        "count",
        "durability",
        "state",
        "props",
        "flags",
    ]));
    assert_eq!(fields(&combined), item_fields);

    // The server's player view, then the fields its war and social decorations add.
    let server = names(&[
        "id",
        "kind",
        "nation",
        "hp_max",
        "mp",
        "mp_max",
        "position",
        "gm",
        "protected",
        "posture",
        "clan",
        "rank_mark",
        "counters",
        "points",
        "points_month",
        "title",
        "commander",
        "is_ruler",
        "in_enemy_home",
        "in_own_home",
        "war",
        "wars",
        "nation_events",
        "areas",
        "name",
        "money",
        "character_id",
        "base_stats",
        "skill_pages",
        "quest_events",
        "form",
        "in_party",
        "party_leader",
        "bag_free",
        "race",
        "class",
        "level",
        "zone",
        "hp",
        "stats",
        "equipment",
        "template",
        "state",
        "base_values",
        "statuses",
        "states",
    ]);
    // Not held by the client's item data: rules read them as nil. The server also leaves `areas`, `template` and
    // `state` nil in this view.
    let absent = names(&[
        "position",
        "counters",
        "points",
        "points_month",
        "commander",
        "is_ruler",
        "in_enemy_home",
        "in_own_home",
        "war",
        "wars",
        "nation_events",
        "areas",
        "character_id",
        "skill_pages",
        "quest_events",
        "template",
        "state",
        "statuses",
    ]);
    let client = fields(&character);
    assert!(client.is_subset(&server), "{:?}", client.difference(&server));
    assert_eq!(
        server.difference(&client).cloned().collect::<BTreeSet<_>>(),
        absent
    );
    let equipment = character.field("equipment").unwrap();
    let Value::Map(equipment) = equipment else {
        panic!("equipment is a map: {equipment:?}")
    };
    assert_eq!(equipment.keys().collect::<Vec<_>>(), ["badge"]);
    // The worn item's view has the same fields as the server's `item_view` of it (one items table here).
    assert_eq!(fields(&equipment["badge"]), item_fields);
    // Until the inventory arrives the balance is unknown.
    let mut unknown = Fixture::new(None);
    unknown.copy.money_known = false;
    let data = unknown.data(&options);
    let prices = Prices {
        data: &data,
        copy: &unknown.copy,
    };
    let [character, ..] = prices.inputs(view, &item);
    assert!(matches!(character.field("money"), None | Some(Value::Nil)));
    assert_eq!(character.field("bag_free"), Some(Value::Int(3)));
}
