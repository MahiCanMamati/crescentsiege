use cs_formats::table::{ColumnType, KeyType, Lookup, ScalarType, Schema, TableBuilder, TableError};

use super::*;

/// The `quests` schema from before the quest audit: no `list_order` or `offer_sound`, and `giver` a plain list
/// of template IDs.
fn pre_audit_quests(schema: &Schema) -> Schema {
    let columns = schema.columns().iter().filter_map(|column| {
        let mut column = column.clone();
        match column.name.as_str() {
            "list_order" | "offer_sound" => return None,
            "giver" => {
                column.ty = ColumnType::List {
                    item: ScalarType::reference("npc_templates", KeyType::U32),
                    max_items: 8,
                }
            }
            _ => {}
        }
        Some(column)
    });
    Schema::with_constraints(
        columns.collect(),
        None,
        schema.unique_sets().to_vec(),
        schema.references().to_vec(),
    )
    .unwrap()
}

/// SRV-004 (Q-2233): the table loader holds no pre-audit schema. A `quests` table built with the schema from
/// before the quest audit, or with any schema but the profile's, is refused with the schema mismatch message;
/// one built with the profile's schema opens.
#[test]
fn srv_004_a_quests_table_in_another_schema_is_refused() {
    let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
    let current = profile.tables().schema("quests").unwrap().clone();
    let id: AssetId = compiled_table_id("quests").parse().unwrap();
    let build = |schema: &Schema| {
        TableBuilder::<()>::new(schema)
            .finish(&|_: &str, _: KeyRef<'_>| Lookup::Found)
            .unwrap()
            .into_bytes()
    };
    let limits = Limits::default();
    open_table("quests", &id, build(&current), &profile, &limits).unwrap();
    let nations = profile.tables().schema("nations").unwrap().clone();
    for other in [pre_audit_quests(&current), nations] {
        assert_ne!(other.hash(), current.hash());
        let error = open_table("quests", &id, build(&other), &profile, &limits).unwrap_err();
        let expected = TableError::SchemaMismatch {
            expected: current.hash(),
            found: other.hash(),
        };
        assert_eq!(error, format!("{id}: {expected}"));
    }
}
