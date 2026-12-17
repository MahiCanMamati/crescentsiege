//! REF-020A (Q-1965, Q-1966): a start's `nation_tax` and `castle_tax`, checked against the release and seeded into the
//! replay server's storage before entry.

use std::collections::BTreeMap;

use cs_engine::assets::Result;
use cs_formats::table::Value;
use cs_profile::{
    ProfileValue,
    engine::ui_bindings::social::{list_field, records, uint_field},
};
use cs_server::content::ContentBundle;
use cs_storage::{
    SqliteStorage, Storage,
    castles::{Castle, CastleCommit},
};

use super::{Content, server::nation_id, start::Start};

/// The start's tax rates as the release resolves them, and the setup notes that record them.
#[derive(Default)]
pub(super) struct Taxes {
    /// Q-1965: each `nation_tax` nation's rate, by nation ID.
    pub nations: BTreeMap<u8, u8>,
    /// Q-1966: each castle `castle_tax` names, by castle ID.
    castles: BTreeMap<u8, CastleRates>,
    pub notes: Vec<String>,
}

/// One `castle.definitions` castle of the release: its town count and its rates' maximum and default (WAR-100).
struct CastleDefinition {
    towns: usize,
    rate_max: u8,
    rate_default: u8,
}

/// Q-1966: a castle's town count and default rate, and the town rates the start gives, by town index.
struct CastleRates {
    towns: usize,
    rate_default: u8,
    given: BTreeMap<usize, u8>,
}

fn castle_definitions(content: &ContentBundle) -> BTreeMap<u8, CastleDefinition> {
    records(&content.profile, "castle.definitions")
        .filter_map(|castle: &ProfileValue| {
            let field = |key| uint_field(Some(castle), key).and_then(|value| u8::try_from(value).ok());
            Some((
                field("id")?,
                CastleDefinition {
                    towns: list_field(Some(castle), "towns").map_or(0, <[ProfileValue]>::len),
                    rate_max: field("rate_max")?,
                    rate_default: field("rate_default").unwrap_or_default(),
                },
            ))
        })
        .collect()
}

/// Q-1965, Q-1966 (REF-020A): the start's `nation_tax` and `castle_tax` checked against the release, before anything
/// is seeded. Each nation is one the release's `nations` table defines (by ID or name, as Q-1733) and is listed once,
/// at a rate within `ruler.tax_max` (WAR-094); each castle is a `castle.definitions` castle, each town an index within
/// its `towns`, at a rate within the castle's `rate_max` (WAR-100, WAR-103). Each key given makes one setup note,
/// holding the start's note naming the frame that shows the taxed price.
pub(super) fn check(content: &ContentBundle, source: &Content, start: &Start) -> Result<Taxes> {
    let mut taxes = Taxes::default();
    let nations = content.tables.get("nations");
    let tax_max = content.profile.int("ruler.tax_max");
    for entry in &start.nation_tax {
        let id = nation_id(content, source, &entry.nation)
            .filter(|&id| {
                id != 0
                    && nations
                        .and_then(|table| table.get(u32::from(id)))
                        .is_some_and(|row| matches!(row.get("name"), Some(Value::Text(_) | Value::Str(_))))
            })
            .ok_or_else(|| {
                format!(
                    "session.start.nation_tax names nation {}, which the release does not define (Q-1965)",
                    entry.nation
                )
            })?;
        if let Some(max) = tax_max.filter(|&max| i64::from(entry.rate) > max) {
            return Err(format!(
                "session.start.nation_tax rate {} for nation {id} is above ruler.tax_max ({max}) (Q-1965)",
                entry.rate
            )
            .into());
        }
        if taxes.nations.insert(id, entry.rate).is_some() {
            return Err(format!("session.start.nation_tax lists nation {id} twice (Q-1965)").into());
        }
    }
    let definitions = castle_definitions(content);
    for entry in &start.castle_tax {
        let castle = definitions.get(&entry.castle).ok_or_else(|| {
            format!(
                "session.start.castle_tax names castle {}, which is not a castle.definitions castle of the release \
                 (Q-1966)",
                entry.castle
            )
        })?;
        let town = usize::from(entry.town);
        if town >= castle.towns {
            return Err(format!(
                "session.start.castle_tax town {} is not a town of castle {}, which has {} (Q-1966)",
                entry.town, entry.castle, castle.towns
            )
            .into());
        }
        if entry.rate > castle.rate_max {
            return Err(format!(
                "session.start.castle_tax rate {} for castle {} town {} is above its rate_max ({}) (Q-1966)",
                entry.rate, entry.castle, entry.town, castle.rate_max
            )
            .into());
        }
        // Start::validate refuses a castle town listed twice.
        taxes
            .castles
            .entry(entry.castle)
            .or_insert_with(|| CastleRates {
                towns: castle.towns,
                rate_default: castle.rate_default,
                given: BTreeMap::new(),
            })
            .given
            .insert(town, entry.rate);
    }
    if let Some(note) = start.nation_tax_note().filter(|_| !taxes.nations.is_empty()) {
        let rates: Vec<_> = taxes
            .nations
            .iter()
            .map(|(nation, rate)| format!("nation {nation} at {rate}%"))
            .collect();
        taxes.notes.push(format!(
            "nation_tax set before entry: {} (Q-1965): {note}",
            rates.join(", ")
        ));
    }
    if let Some(note) = start.castle_tax_note().filter(|_| !start.castle_tax.is_empty()) {
        let rates: Vec<_> = start
            .castle_tax
            .iter()
            .map(|entry| format!("castle {} town {} at {}%", entry.castle, entry.town, entry.rate))
            .collect();
        taxes.notes.push(format!(
            "castle_tax set before entry: {} (Q-1966): {note}",
            rates.join(", ")
        ));
    }
    Ok(taxes)
}

/// Q-1966 (REF-020A, WAR-103, WAR-130): each castle's town rates in the stored castle state, which the server restores
/// when it starts. A castle the storage already holds keeps its owner, its other towns' rates and its other state;
/// otherwise the row is a new castle's (no owner, nothing collected, `rate_default` in the other towns), as the
/// server makes one.
pub(super) fn seed_castles(storage: &SqliteStorage, world: u16, taxes: &Taxes) -> Result<()> {
    if taxes.castles.is_empty() {
        return Ok(());
    }
    let mut stored: BTreeMap<u8, Castle> = storage
        .castles(world)?
        .into_iter()
        .map(|castle| (castle.id, castle))
        .collect();
    let castles = taxes
        .castles
        .iter()
        .map(|(&id, rates)| {
            let mut castle = stored.remove(&id).unwrap_or_else(|| Castle {
                id,
                ..Castle::default()
            });
            castle.rates.resize(rates.towns, rates.rate_default);
            // `check` gives only towns within the castle's `towns`, which the rates now hold.
            for (&town, &rate) in &rates.given {
                if let Some(slot) = castle.rates.get_mut(town) {
                    *slot = rate;
                }
            }
            castle
        })
        .collect();
    storage.commit_castle(&CastleCommit {
        world,
        castles,
        ..CastleCommit::default()
    })?;
    Ok(())
}
