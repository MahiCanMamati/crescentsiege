//! Q-1967 (REF-020A): a start's `[server]` key that is no profile key but names a row of a `<namespace>/constants`
//! table (the `name`/`value` layout) replaces that row's `value` in the replay's copy of the release.

use cs_engine::assets::Result;
use cs_formats::table::{
    ColumnType, InputValue, KeyRef, NoResolver, RowInput, ScalarType, Table, TableBuilder, Value,
};
use cs_server::content::ContentBundle;

/// The last segment of a constants table's name.
const CONSTANTS: &str = "constants";

/// The constants row a `[server]` key names: its table and asset, and the value the release gives it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ConstantRow {
    /// The table's name, `<namespace>/constants`.
    pub table: String,
    /// The table's asset in the release.
    pub asset: String,
    /// The release's value.
    pub was: f64,
}

/// Whether `table` has the constants layout: a string key column `name` and a numeric scalar column `value`.
fn constants_layout(table: &Table) -> bool {
    let schema = table.schema();
    let key = schema.key_column();
    let numeric = schema.column("value").is_some_and(|column| {
        matches!(
            column.ty,
            ColumnType::Scalar(ScalarType::Int { .. } | ScalarType::Float { .. })
        )
    });
    key.name == "name" && matches!(key.ty, ColumnType::Scalar(ScalarType::String { .. })) && numeric
}

/// The value of row `key` in a constants-layout table, as a number.
fn number(table: &Table, key: &str) -> Option<f64> {
    match table.get(KeyRef::Str(key))?.get("value")? {
        Value::F64(value) => Some(value),
        Value::F32(value) => Some(f64::from(value)),
        Value::Int(value) => Some(value as f64),
        Value::UInt(value) => Some(value as f64),
        _ => None,
    }
}

/// Q-1967: the `<namespace>/constants` row `key` names in the release, if any table of that layout has it; a key two
/// such tables hold is refused, as the replay could not tell which the setup means.
pub(super) fn find(content: &ContentBundle, key: &str) -> Result<Option<ConstantRow>> {
    let mut found = None;
    for (name, table) in &content.tables {
        if name.rsplit('/').next() != Some(CONSTANTS) || !constants_layout(table) {
            continue;
        }
        let Some(was) = number(table, key) else {
            continue;
        };
        if let Some(ConstantRow { table: first, .. }) = &found {
            return Err(format!(
                "session.start.server {key:?} names a row of both {first} and {name}; the replay cannot tell which \
                 (Q-1967)"
            )
            .into());
        }
        found = Some(ConstantRow {
            table: name.clone(),
            asset: format!("tables/{name}.cstbl"),
            was,
        });
    }
    Ok(found)
}

/// Q-1967: the given `[server]` value of a constants row: a number, the encoded value.
pub(super) fn given(key: &str, value: &toml::Value) -> Result<f64> {
    match value {
        toml::Value::Integer(value) => Ok(*value as f64),
        toml::Value::Float(value) => Ok(*value),
        _ => Err(format!(
            "session.start.server {key:?}: a constants row takes its encoded number, not {value} (Q-1967)"
        )
        .into()),
    }
}

/// Q-1967: the table `bytes` rebuilt with each `(key, value)` row's `value` replaced; every other row and column
/// is kept as read.
pub(super) fn rewrite(bytes: &[u8], edits: &[(&str, f64)]) -> Result<Vec<u8>> {
    let table = Table::from_bytes(bytes)?;
    let schema = table.schema();
    let value_column = schema
        .column("value")
        .ok_or("constants table has no value column (Q-1967)")?;
    let integer = matches!(value_column.ty, ColumnType::Scalar(ScalarType::Int { .. }));
    let mut builder = TableBuilder::<usize>::new(schema);
    let mut applied = 0;
    for row in table.rows() {
        let edit = match row.key() {
            KeyRef::Str(name) => edits
                .iter()
                .find(|(key, _)| *key == name)
                .map(|&(_, value)| value),
            _ => None,
        };
        let mut input = RowInput::new(row.index());
        for (index, column) in schema.columns().iter().enumerate() {
            let cell = match edit {
                Some(value) if column.name == "value" => {
                    applied += 1;
                    if integer {
                        if value.fract() != 0.0 {
                            return Err(format!(
                                "constants row {:?}: {value} is not a whole number for an integer value column \
                                 (Q-1967)",
                                row.key()
                            )
                            .into());
                        }
                        InputValue::Int(value as i128)
                    } else {
                        InputValue::Float(value)
                    }
                }
                _ => input_value(&row.value(index).unwrap_or(Value::Null)),
            };
            input.push(column.name.clone(), cell, None);
        }
        builder.push_row(input);
    }
    if applied != edits.len() {
        return Err("a constants row named by the start is missing from its table (Q-1967)".into());
    }
    Ok(builder
        .finish(&NoResolver)
        .map_err(|error| format!("constants table rebuild failed: {error} (Q-1967)"))?
        .into_bytes())
}

/// A read value back in the builder's input form.
pub(super) fn input_value(value: &Value<'_>) -> InputValue {
    if let Some(fields) = value.record_fields() {
        return InputValue::record(
            fields
                .map(|(name, value)| (name.to_owned(), input_value(value)))
                .collect(),
        );
    }
    match value {
        Value::Null => InputValue::Null,
        Value::Bool(value) => InputValue::Bool(*value),
        Value::Int(value) => InputValue::Int(i128::from(*value)),
        Value::UInt(value) => InputValue::Int(i128::from(*value)),
        Value::F32(value) => InputValue::Float(f64::from(*value)),
        Value::F64(value) => InputValue::Float(*value),
        Value::Str(text) | Value::Text(text) | Value::Asset(text) => InputValue::Str((*text).to_owned()),
        Value::Enum { name, .. } => InputValue::Str((*name).to_owned()),
        Value::Flags(flags) => InputValue::List(
            flags
                .names()
                .map(|name| InputValue::Str(name.to_owned()))
                .collect(),
        ),
        Value::List(items) => InputValue::List(items.iter().map(input_value).collect()),
    }
}

#[cfg(test)]
mod tests {
    use cs_formats::table::{ColumnDef, Schema};

    use super::*;

    fn constants(value: ScalarType, rows: &[(&str, InputValue)]) -> Vec<u8> {
        let schema = Schema::new(vec![
            ColumnDef::new("name", ColumnType::Scalar(ScalarType::String { max_len: 64 })).key(),
            ColumnDef::new("value", ColumnType::Scalar(value)),
        ])
        .unwrap();
        let mut builder = TableBuilder::<()>::new(&schema);
        for (name, value) in rows {
            assert!(builder.push_row(RowInput::new(()).with("name", *name).with("value", value.clone())));
        }
        builder.finish(&NoResolver).unwrap().into_bytes()
    }

    fn float() -> ScalarType {
        ScalarType::Float {
            ty: cs_formats::table::FloatType::F64,
            min: None,
            max: None,
        }
    }

    /// Q-1967: the named row's value is replaced, the others and an unedited rebuild are kept byte for byte.
    #[test]
    fn q1967_rewrite_replaces_only_the_named_rows_value() {
        let bytes = constants(
            float(),
            &[
                ("rule.premium", InputValue::Float(1.0)),
                ("sale_divisor", InputValue::Float(6.0)),
            ],
        );
        assert_eq!(rewrite(&bytes, &[]).unwrap(), bytes);
        let rewritten = rewrite(&bytes, &[("rule.premium", 0.0)]).unwrap();
        let table = Table::from_bytes(&rewritten).unwrap();
        assert!(constants_layout(&table));
        assert_eq!(number(&table, "rule.premium"), Some(0.0));
        assert_eq!(number(&table, "sale_divisor"), Some(6.0));
        assert_eq!(
            rewritten,
            constants(
                float(),
                &[
                    ("rule.premium", InputValue::Float(0.0)),
                    ("sale_divisor", InputValue::Float(6.0)),
                ],
            )
        );
    }

    /// Q-1967: a missing row and a fraction for an integer column are refused; a value must be a number.
    #[test]
    fn q1967_rewrite_and_values_refuse_what_the_row_cannot_take() {
        let integer = ScalarType::Int {
            ty: cs_formats::table::IntType::I32,
            min: None,
            max: None,
        };
        let bytes = constants(integer, &[("level_cap", InputValue::Int(80))]);
        let rewritten = rewrite(&bytes, &[("level_cap", 60.0)]).unwrap();
        assert_eq!(
            number(&Table::from_bytes(&rewritten).unwrap(), "level_cap"),
            Some(60.0)
        );
        assert!(rewrite(&bytes, &[("level_cap", 1.5)]).is_err());
        assert!(rewrite(&bytes, &[("absent", 1.0)]).is_err());
        assert_eq!(given("k", &toml::Value::Integer(0)).unwrap(), 0.0);
        assert_eq!(given("k", &toml::Value::Float(0.5)).unwrap(), 0.5);
        assert!(given("k", &toml::Value::String("none".into())).is_err());
    }
}
