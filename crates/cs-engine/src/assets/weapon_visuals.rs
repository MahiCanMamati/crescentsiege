//! FXR-086's client-side `weapon_visuals(item)` rule run in the profile's script sandbox, for the dresser (ITM-080).
//!
//! cs-world's dresser asks its item catalog for each worn hand item's visuals; a catalog given a
//! [`ScriptedWeaponVisuals`] calls the profile's scripted rule on the item's combined view (ITM-027) and maps its
//! result: a glow or hit effect ID of 0 is none, and so is a missing colour. A profile that does not script the rule
//! keeps the built-in rule, the item's own columns.
//!
//! **Failures.** A script that errors, runs over its limits or returns an invalid value is logged by the host, which
//! answers with the default rule's result (ARCH-052), so the dresser gets the item's columns. A call the host refuses
//! (an input that does not fit the signature) or a result this module cannot map is logged once per item number and
//! also falls back to the built-in rule. A rule the host has disabled after repeated failures is the built-in rule.
//!
//! **Locking.** The host's lock is taken twice per hand item each time an outfit is built (on an equipment or
//! appearance change, never per frame): briefly to see whether the rule is scripted, then for the call alone; the
//! item's view is built in between, unlocked.

use std::collections::HashSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use cs_formats::table::Value as Cell;
use cs_script::{MAX_SAFE_INTEGER, ScriptHost, Value, View};
use cs_world::effects::glow::WeaponVisuals;
use cs_world::items::outfit::WeaponVisualsRule;
use cs_world::items::{ItemValue, ItemView};

/// The rule's name in the profile's registry.
pub const WEAPON_VISUALS: &str = "weapon_visuals";

/// The profile's scripted `weapon_visuals` (FXR-086), for [`cs_world::items::ItemCatalog::set_weapon_visuals`].
pub struct ScriptedWeaponVisuals {
    host: Arc<Mutex<ScriptHost>>,
    /// The item numbers whose call could not be used, warned about once each.
    warned: Mutex<HashSet<u32>>,
}

impl fmt::Debug for ScriptedWeaponVisuals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedWeaponVisuals").finish_non_exhaustive()
    }
}

impl ScriptedWeaponVisuals {
    /// The rule for an item catalog when `host` scripts `weapon_visuals`; `None`, the built-in rule, when there is no
    /// host or it does not script the rule.
    #[must_use]
    pub fn bind(host: Option<&Arc<Mutex<ScriptHost>>>) -> Option<Arc<dyn WeaponVisualsRule>> {
        let host = host?;
        let scripted = host.lock().is_ok_and(|host| host.is_scripted(WEAPON_VISUALS));
        scripted.then(|| {
            Arc::new(Self {
                host: Arc::clone(host),
                warned: Mutex::default(),
            }) as Arc<dyn WeaponVisualsRule>
        })
    }

    /// Logs once per item number that its call gave nothing usable.
    fn warn(&self, item: u32, problem: &dyn fmt::Display) {
        let first = self
            .warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(item);
        if first {
            tracing::warn!(
                rule = WEAPON_VISUALS,
                item,
                %problem,
                "weapon visuals rule gave no usable result; using the item's own columns"
            );
        }
    }
}

impl WeaponVisualsRule for ScriptedWeaponVisuals {
    fn weapon_visuals(&self, item: ItemView<'_>) -> Option<WeaponVisuals> {
        if !self.host.lock().ok()?.is_scripted(WEAPON_VISUALS) {
            return None;
        }
        let input = item_rule_view(item);
        let output = self.host.lock().ok()?.call(WEAPON_VISUALS, &[input]);
        let visuals = match output {
            Ok(output) => visuals_from_rule(&output),
            Err(error) => Err(error.to_string()),
        };
        visuals.map_err(|problem| self.warn(item.id(), &problem)).ok()
    }
}

/// The rule's `item` input: the combined view (ITM-027), every column by name with `id`, `base` and `variant`. A
/// column with no rule value (an integer beyond ±2^53, ARCH-055) is left out.
fn item_rule_view(item: ItemView<'_>) -> Value {
    let mut fields: Vec<(&str, Value)> = item
        .columns()
        .filter_map(|(name, value)| Some((name, item_value(value)?)))
        .collect();
    fields.push(("id", Value::Int(item.id().into())));
    Value::View(View::new(fields))
}

fn item_value(value: ItemValue<'_>) -> Option<Value> {
    let cell = match value {
        ItemValue::Null => Cell::Null,
        ItemValue::Bool(value) => Cell::Bool(value),
        ItemValue::Int(value) => Cell::Int(value),
        ItemValue::UInt(value) => Cell::UInt(value),
        ItemValue::F32(value) => Cell::F32(value),
        ItemValue::F64(value) => Cell::F64(value),
        ItemValue::Str(value) => Cell::Str(value),
        ItemValue::Text(value) => Cell::Text(value),
        ItemValue::Asset(value) => Cell::Asset(value),
        ItemValue::Enum { index, name } => Cell::Enum { index, name },
        ItemValue::Flags(flags) => return Some(Value::Flags(flags.names().map(str::to_owned).collect())),
        ItemValue::List(values) => Cell::List(values),
    };
    cell_value(&cell)
}

fn cell_value(cell: &Cell<'_>) -> Option<Value> {
    if let Some(fields) = cell.record_fields() {
        return Some(Value::record(
            fields
                .map(|(name, value)| Some((name, cell_value(value)?)))
                .collect::<Option<Vec<_>>>()?,
        ));
    }
    let int = |value: i64| {
        (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER)
            .contains(&value)
            .then_some(Value::Int(value))
    };
    Some(match cell {
        Cell::Null => Value::Nil,
        Cell::Bool(value) => Value::Bool(*value),
        Cell::Int(value) => int(*value)?,
        Cell::UInt(value) => int(i64::try_from(*value).ok()?)?,
        Cell::F32(value) => Value::Real(f64::from(*value)),
        Cell::F64(value) => Value::Real(*value),
        Cell::Str(value) | Cell::Text(value) | Cell::Asset(value) => Value::str(value),
        Cell::Enum { name, .. } => Value::enum_name(name),
        Cell::Flags(flags) => Value::Flags(flags.names().map(str::to_owned).collect()),
        Cell::List(items) => Value::List(items.iter().map(cell_value).collect::<Option<_>>()?),
    })
}

/// Maps the rule's result, a record of `glow_effect`, `trail_colour` and `hit_effect` (FXR-086): an effect ID of 0
/// is none, and a missing or `nil` field is none. Anything else is an error naming the field.
fn visuals_from_rule(output: &Value) -> Result<WeaponVisuals, String> {
    let Value::Record(fields) = output else {
        return Err(format!("expected a record, got {output:?}"));
    };
    let field = |name: &str| fields.get(name).filter(|value| **value != Value::Nil);
    let effect = |name: &str| match field(name) {
        None => Ok(None),
        Some(Value::Int(id)) => u32::try_from(*id)
            .map(NonZeroU32::new)
            .map_err(|_| format!("{name} {id} is not an effect ID")),
        Some(other) => Err(format!("{name} is not an effect ID: {other:?}")),
    };
    let trail_colour = match field("trail_colour") {
        None => None,
        Some(Value::List(parts)) => {
            let parts: Option<Vec<u8>> = parts
                .iter()
                .map(|part| match part {
                    Value::Int(part) => u8::try_from(*part).ok(),
                    _ => None,
                })
                .collect();
            Some(
                parts
                    .and_then(|parts| <[u8; 4]>::try_from(parts).ok())
                    .ok_or_else(|| format!("trail_colour is not four parts of 0 to 255: {output:?}"))?,
            )
        }
        Some(other) => return Err(format!("trail_colour is not a colour: {other:?}")),
    };
    Ok(WeaponVisuals {
        glow_effect: effect("glow_effect")?,
        trail_colour,
        hit_effect: effect("hit_effect")?,
    })
}

#[cfg(test)]
mod tests {
    use cs_formats::table::{NoResolver, SourceFormat, source::SourceOptions, source::compile_format};
    use cs_profile::engine::{engine_tables, items::ITEMS, profile_schema};
    use cs_profile::{MemorySource, compiled_table_id};
    use cs_world::items::{ItemAudience, ItemCatalog, ItemProfile};

    use super::*;
    use crate::assets::load_item_profile;

    const ITEM_ROWS: &str = "
[[row]]
id = 10
name = 'item.glowing'
category = 'weapon'
kind = 7
attack = 30
glow_effect = 11
trail_colour = [3, 5, 7, 9]
hit_effect = 13
[[row]]
id = 20
name = 'item.plain'
category = 'weapon'
kind = 0
attack = 0
";
    const EFFECT_ROWS: &str = "id,effect\n11,blade.csglow\n13,hit.cseffect\n";

    /// The client's item catalog of a synthetic profile with `script` as its `profile/rules/visuals.luau`, if any,
    /// loaded as the client loads one, and its script host.
    fn catalog(script: Option<&str>) -> (ItemCatalog, Option<Arc<Mutex<ScriptHost>>>) {
        let mut source = MemorySource::new()
            .with(
                "profile/profile.toml",
                "name = 'visuals-rule'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['items']\n",
            )
            .with("profile/items.toml", "");
        if let Some(script) = script {
            source = source.with("profile/rules/visuals.luau", script);
        }
        let schema = profile_schema().unwrap();
        let tables = engine_tables().unwrap();
        let (profile, host): (ItemProfile, _) = load_item_profile(&source, &schema, &tables).unwrap();
        for (table, format, rows) in [
            (ITEMS, SourceFormat::Toml, ITEM_ROWS),
            ("effects", SourceFormat::Csv, EFFECT_ROWS),
        ] {
            let bytes = compile_format(
                profile.profile().tables().schema(table).unwrap(),
                table,
                rows.as_bytes(),
                format,
                &NoResolver,
                &SourceOptions::default(),
            )
            .unwrap()
            .bytes;
            source.insert(compiled_table_id(table), bytes);
        }
        let host = host.map(|host| Arc::new(Mutex::new(host)));
        let items = ItemCatalog::open(profile, &source, ItemAudience::Client)
            .unwrap()
            .with_weapon_visuals(ScriptedWeaponVisuals::bind(host.as_ref()));
        (items, host)
    }

    fn visuals(items: &ItemCatalog, number: u32) -> WeaponVisuals {
        items.weapon_visuals(items.resolve(number).unwrap())
    }

    fn columns() -> WeaponVisuals {
        WeaponVisuals::from_item_columns(Some(11), Some([3, 5, 7, 9]), Some(13))
    }

    // ITM-080, FXR-086: a profile's scripted rule runs on the item's combined view and its result is the item's
    // visuals, here a glow and hit effect computed from the item's `attack` rather than its `glow_effect` and
    // `hit_effect` columns, and a colour of its own.
    #[test]
    fn itm_080_the_scripted_weapon_visuals_rule_gives_the_items_visuals() {
        let (items, host) = catalog(Some(
            "return { weapon_visuals = function(item)
                return { glow_effect = item.attack + 100, trail_colour = { 1, 2, 3, item.kind },
                         hit_effect = item.id + item.attack }
            end }",
        ));
        assert!(host.unwrap().lock().unwrap().is_scripted(WEAPON_VISUALS));
        assert_eq!(
            visuals(&items, 10),
            WeaponVisuals {
                glow_effect: NonZeroU32::new(130),
                trail_colour: Some([1, 2, 3, 7]),
                hit_effect: NonZeroU32::new(40),
            }
        );
    }

    // FXR-086: without a scripted rule the built-in one gives the item's own columns, and no rule is bound.
    #[test]
    fn fxr_086_without_a_scripted_rule_the_columns_are_the_visuals() {
        let (items, host) = catalog(None);
        assert!(host.is_none());
        assert!(ScriptedWeaponVisuals::bind(None).is_none());
        assert_eq!(visuals(&items, 10), columns());
        assert_eq!(visuals(&items, 20), WeaponVisuals::default());
    }

    // FXR-086: a glow or hit effect ID of 0 is none, and so is a colour the rule leaves out or sets to nil, even for
    // an item whose columns have all three.
    #[test]
    fn fxr_086_zero_ids_and_no_colour_are_none() {
        for script in [
            "return { weapon_visuals = function(item) return { glow_effect = 0, hit_effect = 0 } end }",
            "return { weapon_visuals = function(item)
                return { glow_effect = 0, trail_colour = nil, hit_effect = 0 }
            end }",
            "return { weapon_visuals = function(item) return {} end }",
        ] {
            let (items, _) = catalog(Some(script));
            assert_eq!(visuals(&items, 10), WeaponVisuals::default(), "{script}");
        }
    }

    // FXR-086, ARCH-052: a rule that errors or returns an invalid value falls back to the default rule, the item's
    // columns, without a panic; so does a result that cannot be mapped, which is warned about once per item.
    #[test]
    fn fxr_086_a_failing_rule_falls_back_to_the_columns() {
        for script in [
            "return { weapon_visuals = function(item) error('broken rule') end }",
            "return { weapon_visuals = function(item) return { glow_effect = -4 } end }",
            "return { weapon_visuals = function(item) return { trail_colour = { 1, 2, 300, 4 } } end }",
            "return { weapon_visuals = function(item) return 'glow' end }",
        ] {
            let (items, host) = catalog(Some(script));
            assert_eq!(visuals(&items, 10), columns(), "{script}");
            assert_eq!(visuals(&items, 20), WeaponVisuals::default(), "{script}");
            assert!(
                host.unwrap().lock().unwrap().consecutive_failures(WEAPON_VISUALS) > 0,
                "{script}"
            );
        }
        for malformed in [
            Value::Int(3),
            Value::record([("glow_effect", Value::Int(-1))]),
            Value::record([("hit_effect", Value::str("x"))]),
            Value::record([("trail_colour", Value::List(vec![Value::Int(1); 3]))]),
            Value::record([("trail_colour", Value::List(vec![Value::Int(256); 4]))]),
        ] {
            assert!(visuals_from_rule(&malformed).is_err(), "{malformed:?}");
        }
        let (items, host) = catalog(Some("return { weapon_visuals = function(item) return {} end }"));
        let rule = ScriptedWeaponVisuals::bind(host.as_ref()).unwrap();
        let rule = format!("{rule:?}");
        assert!(rule.contains("ScriptedWeaponVisuals"), "{rule}");
        let scripted = ScriptedWeaponVisuals {
            host: host.unwrap(),
            warned: Mutex::default(),
        };
        scripted.warn(10, &"malformed");
        scripted.warn(10, &"malformed");
        assert_eq!(*scripted.warned.lock().unwrap(), HashSet::from([10]));
        assert_eq!(
            scripted.weapon_visuals(items.resolve(10).unwrap()),
            Some(WeaponVisuals::default())
        );
    }
}
