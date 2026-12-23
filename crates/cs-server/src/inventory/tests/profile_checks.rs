//! Inventory profile checks at load (ISV-010, ISV-081) and the mall placement plan (ISV-014).

use cs_formats::table::{ColumnDef, ScalarType};

use super::*;

/// A worn area, a four-place bag and a storage area, with `extra` appended as more rows.
fn areas(extra: &str) -> String {
    format!(
        r#"
[[row]]
id = 0
key = 'worn'
kind = 'worn'
[[row]]
id = 1
key = 'bag'
kind = 'bag'
size = 4
[[row]]
id = 4
key = 'storage'
kind = 'storage'
size = 24
pages = 2
{extra}"#
    )
}

/// The parent module's test items plus one that never merges into a storage stack.
fn items() -> String {
    format!("{ITEMS}[[row]]\nid = 106\nname = 'item.seed'\nstack_max = 10\nflags = ['no_store_merge']\n")
}

/// The test catalog, with `items_toml` as `profile/items.toml`; `areas` rows are compiled and opened (checked) when given.
fn catalog(items_toml: &str, areas: Option<&str>) -> (ItemCatalog, BTreeMap<String, Arc<Table>>) {
    let mut assets = MemorySource::new()
        .with(
            "profile/profile.toml",
            "name = 'inventory-test'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['items']\n",
        )
        .with("profile/items.toml", items_toml);
    let profile = ItemProfile::load(&assets, &profile_schema().unwrap(), &engine_tables().unwrap()).unwrap();
    let items = items();
    let mut names = vec![("items", items.as_str())];
    names.extend(areas.map(|areas| ("inventory_areas", areas)));
    for (name, text) in names {
        let schema = profile.profile().tables().schema(name).unwrap();
        let compiled = source::compile_format(
            schema,
            name,
            text.as_bytes(),
            SourceFormat::Toml,
            &NoResolver,
            &source::SourceOptions {
                table_name: Some(name.to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
        assets.insert(cs_profile::compiled_table_id(name), compiled.bytes);
    }
    let mut tables = BTreeMap::new();
    if areas.is_some() {
        let table = profile
            .profile()
            .tables()
            .open_from(&assets, "inventory_areas")
            .unwrap();
        tables.insert("inventory_areas".to_owned(), Arc::new(table));
    }
    (
        ItemCatalog::open(profile, &assets, ItemAudience::Server).unwrap(),
        tables,
    )
}

fn load(items_toml: &str, areas: Option<&str>) -> Result<InventoryProfile, String> {
    let (catalog, tables) = catalog(items_toml, areas);
    InventoryProfile::load(catalog, &tables)
}

/// A table built straight from rows, without the profile's own checks, so that `InventoryProfile::load`'s checks
/// are the ones that decide. `columns` are (name, type); the first is the u32 key.
fn raw_table(columns: &[(&str, ScalarType)], rows: &[Vec<cs_formats::table::InputValue>]) -> Arc<Table> {
    let defs = columns
        .iter()
        .enumerate()
        .map(|(index, (name, ty))| {
            let def = ColumnDef::scalar(name, ty.clone());
            if index == 0 { def.key() } else { def }
        })
        .collect();
    let schema = Schema::new(defs).unwrap();
    let mut builder = TableBuilder::new(&schema);
    for row in rows {
        let mut input = RowInput::new(());
        for ((name, _), value) in columns.iter().zip(row) {
            input = input.with(*name, value.clone());
        }
        assert!(builder.push_row(input));
    }
    let compiled = builder.finish(&|_: &str, _: KeyRef<'_>| Lookup::Found).unwrap();
    Arc::new(Table::from_bytes(compiled.bytes()).unwrap())
}

fn u32_type() -> ScalarType {
    ScalarType::int(cs_formats::table::IntType::U32)
}

/// Area rows (id, key, kind, size, pages) without the table's own bounds and cross-row checks.
fn raw_areas(rows: &[(u32, &str, &str, u32, u32)]) -> Arc<Table> {
    raw_table(
        &[
            ("id", u32_type()),
            ("key", ScalarType::string()),
            ("kind", ScalarType::string()),
            ("size", u32_type()),
            ("pages", u32_type()),
        ],
        &rows
            .iter()
            .map(|&(id, key, kind, size, pages)| {
                vec![id.into(), key.into(), kind.into(), size.into(), pages.into()]
            })
            .collect::<Vec<_>>(),
    )
}

fn load_with(items_toml: &str, tables: &[(&str, Arc<Table>)]) -> Result<InventoryProfile, String> {
    let (catalog, _) = catalog(items_toml, None);
    let tables = tables
        .iter()
        .map(|(name, table)| ((*name).to_owned(), Arc::clone(table)))
        .collect();
    InventoryProfile::load(catalog, &tables)
}

const BASIC: [(u32, &str, &str, u32, u32); 3] = [
    (0, "worn", "worn", 1, 1),
    (1, "bag", "bag", 4, 1),
    (4, "store", "storage", 24, 2),
];

fn with_areas(extra: &[(u32, &str, &str, u32, u32)]) -> Result<InventoryProfile, String> {
    let rows: Vec<_> = BASIC.iter().chain(extra).copied().collect();
    load_with("", &[("inventory_areas", raw_areas(&rows))])
}

#[test]
fn isv_010_area_ids_stop_at_15() {
    with_areas(&[(15, "last", "extra", 2, 1)]).unwrap();
    let err = with_areas(&[(16, "over", "extra", 2, 1)]).unwrap_err();
    assert!(err.ends_with("column id"), "{err}");
}

#[test]
fn isv_010_pages_divide_the_size() {
    with_areas(&[(6, "pocket", "extra", 4, 2)]).unwrap();
    let err = with_areas(&[(6, "pocket", "extra", 3, 2)]).unwrap_err();
    assert!(err.ends_with("column pages"), "{err}");
    let err = with_areas(&[(6, "pocket", "extra", 33, 33)]).unwrap_err();
    assert!(err.ends_with("column pages"), "{err}");
}

#[test]
fn isv_010_at_most_one_storage_area() {
    let err = with_areas(&[(5, "vault", "storage", 8, 1)]).unwrap_err();
    assert!(err.contains("at most one storage area"), "{err}");
    let err = with_areas(&[(5, "spare", "worn", 1, 1)]).unwrap_err();
    assert!(err.contains("one worn area"), "{err}");
}

#[test]
fn isv_151_carried_places_reach_1024_but_storage_does_not_count() {
    let worn = usize::from(with_areas(&[]).unwrap().areas[&0].size);
    let fill = u32::try_from(1024 - 4 - worn).unwrap();
    with_areas(&[(6, "pocket", "extra", fill, 1), (5, "pen", "companion", 1024, 1)]).unwrap();
    let err = with_areas(&[(6, "pocket", "extra", fill + 1, 1)]).unwrap_err();
    assert!(err.contains("exceed 1024 places"), "{err}");
    let rows = [
        (0, "worn", "worn", 1, 1),
        (1, "bag", "bag", fill + 4, 1),
        (4, "store", "storage", 1024, 1),
    ];
    load_with("", &[("inventory_areas", raw_areas(&rows))]).unwrap();
}

fn keyed(count: u32) -> Arc<Table> {
    raw_table(
        &[("id", u32_type()), ("key", ScalarType::string())],
        &(0..count)
            .map(|id| vec![id.into(), format!("p{id}").into()])
            .collect::<Vec<_>>(),
    )
}

#[test]
fn isv_015_at_most_64_item_props() {
    assert_eq!(
        load_with("", &[("item_props", keyed(64))]).unwrap().props.len(),
        64
    );
    let err = load_with("", &[("item_props", keyed(65))]).unwrap_err();
    assert!(err.contains("inventory bounds"), "{err}");
}

#[test]
fn isv_016_state_0_is_normal_and_not_a_row() {
    let states = |id: u32| {
        raw_table(
            &[
                ("id", u32_type()),
                ("key", ScalarType::string()),
                ("flags", ScalarType::flags(&["no_trade"])),
            ],
            &[vec![id.into(), "held".into(), vec!["no_trade"].into()]],
        )
    };
    load_with("", &[("item_states", states(1))]).unwrap();
    let err = load_with("", &[("item_states", states(0))]).unwrap_err();
    assert!(err.contains("inventory bounds"), "{err}");
}

#[test]
fn isv_023_currency_ids_are_1_to_15() {
    let currencies = |id: u32| {
        raw_table(
            &[("id", u32_type()), ("stat", u32_type())],
            &[vec![id.into(), 7u32.into()]],
        )
    };
    for id in [1, 15] {
        assert_eq!(
            load_with("", &[("currencies", currencies(id))])
                .unwrap()
                .currencies[&(id as u8)],
            7
        );
    }
    for id in [0, 16] {
        let err = load_with("", &[("currencies", currencies(id))]).unwrap_err();
        assert!(err.contains("inventory bounds"), "{id}: {err}");
    }
}

#[test]
fn isv_081_player_stat_fields_come_from_the_stats_table() {
    let stats = keyed(0);
    let stats_rows = raw_table(
        &[("id", u32_type()), ("key", ScalarType::string())],
        &[vec![1u32.into(), "str".into()], vec![2u32.into(), "dex".into()]],
    );
    let repair = |condition: &str| format!("[repair]\ncannot_when = '{condition}'\n");
    load_with(&repair("player.str > 1"), &[("stats", Arc::clone(&stats_rows))]).unwrap();
    load_with(&repair("player.level > 1"), &[("stats", stats)]).unwrap();
    let err = load_with(&repair("player.luck > 1"), &[("stats", stats_rows)]).unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
}

/// `repair.cannot_when` passes the profile's name check, so the server's own parse decides its types (ISV-081).
fn with_repair_condition(condition: &str) -> Result<InventoryProfile, String> {
    load(&format!("[repair]\ncannot_when = '{condition}'\n"), None)
}

#[test]
fn isv_081_bare_bool_column_is_a_condition() {
    with_repair_condition("use_dead").unwrap();
    let err = with_repair_condition("weight").unwrap_err();
    assert!(err.contains("requires a comparison"), "{err}");
}

#[test]
fn isv_081_comparison_must_fit_the_column_type() {
    with_repair_condition("weight < 5").unwrap();
    with_repair_condition("slots != []").unwrap();
    for condition in ["weight = stone", "name = 3", "slots < 3"] {
        let err = with_repair_condition(condition).unwrap_err();
        assert!(err.starts_with("repair.cannot_when"), "{condition}: {err}");
    }
}

#[test]
fn isv_081_player_mark_names_a_bool_field() {
    with_repair_condition("player.mark.vip").unwrap();
    with_repair_condition("player.mark.vip & weight < 5").unwrap();
    // Any mark name passes here: marks come from the HUD and skill rows, which the server does not hold.
    with_repair_condition("player.mark.party | count > 1").unwrap();
}

#[test]
fn isv_010_empty_profile_storage_carries_no_weight() {
    let model = load("", None).unwrap();
    assert_eq!(model.areas.keys().copied().collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(model.storage_area(), Some(2));
    assert!(model.visible(1) && !model.visible(2));
    let stone = ItemInstance {
        count: 2,
        ..initial_item(model.catalog.resolve(102).unwrap(), 0)
    };
    let places = Places::from([
        (ItemPlace { area: 1, index: 0 }, stone.clone()),
        (ItemPlace { area: 2, index: 0 }, stone),
    ]);
    assert_eq!(model.weight(&places, false), 6);
}

fn player(character: &Character) -> ItemPlayer<'_> {
    ItemPlayer {
        familiar: None,
        character,
        rule_view: cs_script::Value::Nil,
        rules: None,
    }
}

#[test]
fn isv_014_mall_put_merges_only_the_same_item() {
    let model = model(&areas("")).unwrap();
    let character = character();
    let player = player(&character);
    let stone = initial_item(model.catalog.resolve(102).unwrap(), 0);
    let tonic = initial_item(model.catalog.resolve(103).unwrap(), 0);
    let first = ItemPlace { area: 1, index: 0 };
    let second = ItemPlace { area: 1, index: 1 };
    let before = Places::from([(
        first,
        ItemInstance {
            count: 1,
            ..tonic.clone()
        },
    )]);
    let plan = model
        .plan_mall_put(&before, &stone, 2, &player, None, |_| false)
        .unwrap();
    assert_eq!((plan.places[&first].item, plan.places[&first].count), (103, 1));
    assert_eq!((plan.places[&second].item, plan.places[&second].count), (102, 2));

    // The same item with another durability does not merge either.
    let worn_tonic = ItemInstance {
        count: 1,
        durability: tonic.durability + 1,
        ..tonic.clone()
    };
    let before = Places::from([(first, worn_tonic)]);
    let plan = model
        .plan_mall_put(&before, &tonic, 2, &player, None, |_| false)
        .unwrap();
    assert_eq!((plan.places[&first].count, plan.places[&second].count), (1, 2));

    let before = Places::from([(
        first,
        ItemInstance {
            count: 1,
            ..tonic.clone()
        },
    )]);
    let plan = model
        .plan_mall_put(&before, &tonic, 2, &player, None, |_| false)
        .unwrap();
    assert_eq!(plan.places[&first].count, 3);
    assert!(!plan.places.contains_key(&second));
}

#[test]
fn isv_014_mall_put_skips_locked_bag_places() {
    let model = model(&areas("")).unwrap();
    let character = character();
    let player = player(&character);
    let stone = initial_item(model.catalog.resolve(102).unwrap(), 0);
    let locked = |place: ItemPlace| place.index == 0;
    let plan = model
        .plan_mall_put(&Places::new(), &stone, 2, &player, None, locked)
        .unwrap();
    assert!(!plan.places.contains_key(&ItemPlace { area: 1, index: 0 }));
    assert_eq!(plan.places[&ItemPlace { area: 1, index: 1 }].count, 2);
    // Into storage the lock does not apply.
    let plan = model
        .plan_mall_put(&Places::new(), &stone, 2, &player, Some(4), locked)
        .unwrap();
    assert_eq!(plan.places[&ItemPlace { area: 4, index: 0 }].count, 2);
}

#[test]
fn isv_014_storage_put_merges_unless_the_item_says_no_store_merge() {
    let model = load("", Some(&areas(""))).unwrap();
    let character = character();
    let player = player(&character);
    let first = ItemPlace { area: 4, index: 0 };
    let second = ItemPlace { area: 4, index: 1 };
    for (number, merged) in [(102, true), (106, false)] {
        let item = initial_item(model.catalog.resolve(number).unwrap(), 0);
        let before = Places::from([(
            first,
            ItemInstance {
                count: 1,
                ..item.clone()
            },
        )]);
        let plan = model
            .plan_mall_put(&before, &item, 1, &player, Some(4), |_| true)
            .unwrap();
        if merged {
            assert_eq!(plan.places[&first].count, 2);
            assert!(!plan.places.contains_key(&second));
        } else {
            assert_eq!((plan.places[&first].count, plan.places[&second].count), (1, 1));
        }
        // Into the bags the flag does not matter: both merge.
        let bag = ItemPlace { area: 1, index: 0 };
        let before = Places::from([(
            bag,
            ItemInstance {
                count: 1,
                ..item.clone()
            },
        )]);
        let plan = model
            .plan_mall_put(&before, &item, 1, &player, None, |_| false)
            .unwrap();
        assert_eq!(plan.places[&bag].count, 2, "{number}");
        assert_eq!(plan.places.len(), 1, "{number}");
    }
}

#[test]
fn isv_013_whole_move_into_one_empty_place_keeps_the_serial() {
    let model = load("", Some(&areas(""))).unwrap();
    let character = character();
    let player = player(&character);
    let tonic = initial_item(model.catalog.resolve(103).unwrap(), 0);
    let stone = initial_item(model.catalog.resolve(102).unwrap(), 0);
    let first = ItemPlace { area: 1, index: 0 };
    let empty = Places::new();
    assert!(
        model
            .plan_put(&empty, &tonic, 3, &player, None)
            .unwrap()
            .moves_whole_into_empty(3)
    );
    let held = Places::from([(
        first,
        ItemInstance {
            count: 1,
            ..tonic.clone()
        },
    )]);
    // Merged into a stack: no place was created.
    assert!(
        !model
            .plan_put(&held, &tonic, 3, &player, None)
            .unwrap()
            .moves_whole_into_empty(3)
    );
    // Split over two new places (stack_max 4).
    assert!(
        !model
            .plan_put(&empty, &stone, 6, &player, None)
            .unwrap()
            .moves_whole_into_empty(6)
    );
    // One new place, but only part of the count is in it.
    let part = Places::from([(
        first,
        ItemInstance {
            count: 3,
            ..stone.clone()
        },
    )]);
    assert!(
        !model
            .plan_put(&part, &stone, 2, &player, None)
            .unwrap()
            .moves_whole_into_empty(2)
    );
}

/// Area rows compiled against the engine schema but opened without the profile's cross-row checks.
fn unchecked_areas(text: &str) -> Arc<Table> {
    let schemas = engine_tables().unwrap();
    let compiled = source::compile_format(
        schemas.get("inventory_areas").unwrap(),
        "inventory_areas",
        text.as_bytes(),
        SourceFormat::Toml,
        &NoResolver,
        &source::SourceOptions {
            table_name: Some("inventory_areas".to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    Arc::new(Table::from_bytes(&compiled.bytes).unwrap())
}

fn enabled_by(area: u8, index: u16) -> String {
    format!(
        "[[row]]\nid = 6\nkey = 'pocket'\nkind = 'extra'\nsize = 2\nenabled_by = {{ area = {area}, index = {index} }}\n"
    )
}

#[test]
fn isv_010_enabling_place_must_exist_in_its_area() {
    let load = |extra: &str| load_with("", &[("inventory_areas", unchecked_areas(&areas(extra)))]);
    let model = load(&enabled_by(1, 3)).unwrap();
    let held = Places::from([(
        ItemPlace { area: 1, index: 3 },
        initial_item(model.catalog.resolve(101).unwrap(), 0),
    )]);
    assert_eq!(
        (model.size(6, &Places::new(), false), model.size(6, &held, false)),
        (0, 2)
    );
    for (area, index) in [(1, 4), (1, 9)] {
        let err = load(&enabled_by(area, index)).unwrap_err();
        assert!(
            err.contains("invalid or cyclic enabling place"),
            "{area} {index}: {err}"
        );
    }
    let err = load(&enabled_by(4, 0)).unwrap_err();
    assert!(err.contains("enabling place must be carried"), "{err}");
    let err = load(&enabled_by(9, 0)).unwrap_err();
    assert!(err.contains("enabling place must be carried"), "{err}");
}

#[test]
fn isv_011_enabling_places_may_not_form_a_cycle() {
    let cycle = "[[row]]\nid = 6\nkey = 'pocket'\nkind = 'extra'\nsize = 2\nenabled_by = { area = 7, index = 0 }\n\
                 [[row]]\nid = 7\nkey = 'pouch'\nkind = 'extra'\nsize = 2\nenabled_by = { area = 6, index = 0 }\n";
    let err = load_with("", &[("inventory_areas", unchecked_areas(&areas(cycle)))]).unwrap_err();
    assert!(err.contains("invalid or cyclic enabling place"), "{err}");
    // A chain without a cycle loads.
    let chain = "[[row]]\nid = 6\nkey = 'pocket'\nkind = 'extra'\nsize = 2\nenabled_by = { area = 1, index = 0 }\n\
                 [[row]]\nid = 7\nkey = 'pouch'\nkind = 'extra'\nsize = 2\nenabled_by = { area = 6, index = 1 }\n";
    load_with("", &[("inventory_areas", unchecked_areas(&areas(chain)))]).unwrap();
}

/// The empty-profile areas with ten item properties (ids 0-9) and states 1 (`held`) and 3 (`bound`).
fn with_props_and_states() -> InventoryProfile {
    let states = raw_table(
        &[
            ("id", u32_type()),
            ("key", ScalarType::string()),
            ("flags", ScalarType::flags(&["no_trade"])),
        ],
        &[
            vec![1u32.into(), "held".into(), vec!["no_trade"].into()],
            vec![3u32.into(), "bound".into(), Vec::<&str>::new().into()],
        ],
    );
    load_with("", &[("item_props", keyed(10)), ("item_states", states)]).unwrap()
}

#[test]
fn isv_016_state_names_and_numbers_resolve_to_known_states() {
    let model = with_props_and_states();
    for (text, state) in [
        ("normal", Some(0)),
        ("0", Some(0)),
        ("held", Some(1)),
        ("3", Some(3)),
        ("bound", Some(3)),
    ] {
        assert_eq!(model.state_id(text), state, "{text}");
    }
    for text in ["2", "4", "lost"] {
        assert_eq!(model.state_id(text), None, "{text}");
    }
    assert!(model.has_state(0) && model.has_state(1) && model.has_state(3));
    assert!(!model.has_state(2) && !model.has_state(4));
}

fn props(ids: &[u16]) -> Vec<cs_storage::ItemProperty> {
    ids.iter()
        .map(|&id| cs_storage::ItemProperty { id, value: 1 })
        .collect()
}

#[test]
fn isv_015_put_refuses_unknown_repeated_or_too_many_properties() {
    let model = with_props_and_states();
    let character = character();
    let player = player(&character);
    let stone = initial_item(model.catalog.resolve(102).unwrap(), 0);
    let put = |props: Vec<cs_storage::ItemProperty>, state: u8| {
        let item = ItemInstance {
            props,
            state,
            ..stone.clone()
        };
        model
            .plan_put(&Places::new(), &item, 1, &player, None)
            .map(|plan| plan.places.len())
    };
    assert_eq!(put(props(&[0, 1]), 0), Ok(1));
    assert_eq!(put(props(&[0, 1, 2, 3, 4, 5, 6, 7]), 3), Ok(1));
    for (ids, state) in [
        (&[0, 1, 2, 3, 4, 5, 6, 7, 8][..], 0),
        (&[4, 4], 0),
        (&[12], 0),
        (&[1], 2),
    ] {
        assert_eq!(
            put(props(ids), state),
            Err(ItemError::NotAllowed),
            "{ids:?} state {state}"
        );
    }
    assert_eq!(
        model
            .plan_put(&Places::new(), &stone, 0, &player, None)
            .map(|_| ()),
        Err(ItemError::NotAllowed)
    );
}

#[test]
fn isv_014_put_to_a_place_needs_an_existing_bag_place() {
    let model = load("", None).unwrap();
    let character = character();
    let player = player(&character);
    let stone = initial_item(model.catalog.resolve(102).unwrap(), 0);
    let put = |area, index| {
        model
            .plan_put(
                &Places::new(),
                &stone,
                2,
                &player,
                Some(ItemPlace { area, index }),
            )
            .map(|plan| plan.places.len())
    };
    assert_eq!(put(1, 31), Ok(1));
    for (area, index) in [(0, 0), (2, 0), (1, 32), (7, 0)] {
        assert_eq!(put(area, index), Err(ItemError::Space), "{area} {index}");
    }
    assert!(!model.visible(7));
}
