//! ISV-140's shared price rules, which the client runs for display with the server's inputs (the server's result
//! counts):
//! - `sell_price(character, item, instance)`: the unit price a shop sale quotes, the tooltip's `{sell_price}`
//!   (IWN-051) and the price `ShopSell` sends (IWN-063);
//! - `repair_price(character, item, instance, price_percent)`: the repair tooltip's `{repair_price}` (IWN-057) and
//!   the price `Repair` sends (IWN-064).
//!
//! The inputs have the fields of the server's views: the character as its inventory rule view (the item checks'
//! character with the worn equipment, the carried money and the free bag places), the item as its `item_view` and
//! the instance as its `instance_view`. An unscripted or disabled rule, or a call that fails, keeps the default rule
//! (ISV-140's table), which the server also runs when the package binds no rule.

use std::sync::atomic::Ordering;

use cs_profile::Profile;
use cs_script::{MAX_SAFE_INTEGER, Value, View};
use cs_world::items::{ItemValue, ItemView};

use super::{
    core::{Copy, Data},
    moves::AreaKind,
};
use crate::session::messages::ItemInst;

const SELL: &str = "sell_price";
const REPAIR: &str = "repair_price";

/// The client's side of the shared price rules: the item data, whose player holds the rule host and the character
/// values, and the inventory copy, whose money, worn items and bag places the character view carries.
#[derive(Clone, Copy)]
pub(crate) struct Prices<'a> {
    pub data: &'a Data<'a>,
    pub copy: &'a Copy,
}

impl Prices<'_> {
    /// The unit sale price of `inst`: the scripted `sell_price`, else the default. An item without a view sells for
    /// nothing, as its price is 0.
    pub(crate) fn sell(&self, inst: &ItemInst) -> u64 {
        let Some(view) = self.data.item(inst.item) else {
            return 0;
        };
        self.scripted(SELL, read_price, || self.inputs(view, inst))
            .unwrap_or_else(|| default_sell(self.data.profile, price(view)))
    }

    /// The price of repairing `inst` at `price_percent`: the scripted `repair_price`, else the default. Signed
    /// (Q-2025): negative when the durability exceeds the maximum. None for an item without a view or a durability
    /// maximum, which the server refuses before running the rule.
    pub(crate) fn repair(&self, inst: &ItemInst, price_percent: u16) -> Option<i64> {
        let view = self.data.item(inst.item)?;
        let max = durability_max(view);
        if max == 0 {
            return None;
        }
        self.scripted(REPAIR, read_signed_price, || {
            let [character, item, instance] = self.inputs(view, inst);
            [character, item, instance, Value::Int(price_percent.into())]
        })
        .or_else(|| {
            default_repair(
                self.data.profile,
                price(view),
                max,
                inst.durability,
                price_percent,
            )
        })
    }

    /// The rule's price, or none when the rule is not scripted, is disabled or fails. A script failure is logged by
    /// the host, which answers with the registry default; inputs the host refuses are logged here, once at warning
    /// level.
    fn scripted<T, const N: usize>(
        &self,
        rule: &str,
        read: fn(&Value) -> Option<T>,
        inputs: impl FnOnce() -> [Value; N],
    ) -> Option<T> {
        let checks = &self.data.player.checks;
        let mut host = checks.host.as_ref()?.lock().ok()?;
        if !host.is_scripted(rule) || host.is_disabled(rule) {
            return None;
        }
        match host.call(rule, &inputs()) {
            Ok(output) if host.consecutive_failures(rule) == 0 => read(&output),
            Ok(_) => None,
            Err(error) => {
                if checks.prices_warned.swap(true, Ordering::Relaxed) {
                    tracing::debug!(%error, rule, "client price rule could not run");
                } else {
                    tracing::warn!(%error, rule, "client price rule could not run");
                }
                None
            }
        }
    }

    /// The `character`, `item` and `instance` inputs, as the server's inventory rule view, `item_view` and
    /// `instance_view` give them.
    pub(super) fn inputs(&self, view: ItemView<'_>, inst: &ItemInst) -> [Value; 3] {
        [
            self.character(),
            self.data.check_item(view, inst),
            self.instance(inst),
        ]
    }

    /// The item checks' character view with the server's live inventory fields: `equipment` (the worn area's items
    /// by slot key), `money` (the carried balance, nil until the inventory arrives) and `bag_free` (the empty places
    /// of the bag and extra areas).
    fn character(&self) -> Value {
        let (data, copy) = (self.data, self.copy);
        let areas = copy.areas(data);
        let worn = areas
            .iter()
            .filter(|area| area.kind == AreaKind::Worn)
            .flat_map(|area| copy.slots.range((area.id, 0)..=(area.id, u16::MAX)))
            .map(|(&(_, slot), item)| (slot, item));
        let equipment = data.check_equipment(worn);
        let bag_free = areas
            .iter()
            .filter(|area| matches!(area.kind, AreaKind::Bag | AreaKind::Extra))
            .map(|area| {
                let used = copy.slots.range((area.id, 0)..(area.id, area.size)).count();
                area.size.saturating_sub(u16::try_from(used).unwrap_or(u16::MAX))
            })
            .fold(0_u16, u16::saturating_add);
        let money = if copy.money_known {
            exact(copy.money)
        } else {
            Value::Nil
        };
        let live = [("money", money), ("bag_free", Value::Int(bag_free.into()))];
        match data.check_character(Some(equipment)) {
            Value::View(view) => Value::View(View::new(
                view.fields()
                    .map(|(name, value)| (name.to_owned(), value.clone()))
                    .chain(live.map(|(name, value)| (name.to_owned(), value))),
            )),
            other => other,
        }
    }

    /// The server's `instance_view`: the instance's serial, item, count, durability, state, expiry and props by key.
    fn instance(&self, inst: &ItemInst) -> Value {
        Value::View(View::new([
            ("serial", exact(inst.serial)),
            ("item", Value::Int(inst.item.into())),
            ("count", Value::Int(inst.count.into())),
            ("durability", Value::Int(inst.durability.into())),
            ("state", Value::Int(inst.state.into())),
            ("expiry", inst.expires.map_or(Value::Nil, exact)),
            ("props", self.data.check_props(inst)),
        ]))
    }
}

/// A rule integer when it is exact in a rule (up to 2^53), else its decimal text, as the server passes serials,
/// expiry times and money.
fn exact(value: u64) -> Value {
    i64::try_from(value)
        .ok()
        .filter(|&value| value <= MAX_SAFE_INTEGER)
        .map_or_else(|| Value::Str(value.to_string()), Value::Int)
}

fn read_price(value: &Value) -> Option<u64> {
    match value {
        Value::Int(value) => u64::try_from(*value).ok(),
        Value::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn read_signed_price(value: &Value) -> Option<i64> {
    match value {
        Value::Int(value) => Some(*value),
        Value::Str(value) => value.parse().ok(),
        _ => None,
    }
}

/// The combined item's `price`, 0 without one.
pub(crate) fn price(view: ItemView<'_>) -> u64 {
    match view.get("price") {
        Some(ItemValue::UInt(price)) => price,
        _ => 0,
    }
}

fn durability_max(view: ItemView<'_>) -> u32 {
    view.get("durability_max")
        .and_then(|value| value.as_u32())
        .unwrap_or(0)
}

/// ISV-140's default `sell_price`: `price` ÷ `shop.sell_divisor`, at least 1 when `price` > 0.
pub(crate) fn default_sell(profile: &Profile, price: u64) -> u64 {
    (price / divisor(profile, "shop.sell_divisor", 4)).max(u64::from(price > 0))
}

/// ISV-140's default `repair_price`: ⌈`price` × (M − durability) ÷ M × `price_percent` ÷ 100 ÷ `repair.divisor`⌉,
/// none when M is 0. Signed (Q-2025): a durability above M quotes a negative price, whose ceiling is its truncation
/// toward zero.
pub(crate) fn default_repair(
    profile: &Profile,
    price: u64,
    max: u32,
    durability: u32,
    price_percent: u16,
) -> Option<i64> {
    let missing = i128::from(max) - i128::from(durability);
    let numerator = i128::from(price) * missing * i128::from(price_percent);
    let denominator = i128::from(max) * 100 * i128::from(divisor(profile, "repair.divisor", 2));
    if denominator == 0 {
        return None;
    }
    let ceiling = numerator / denominator + i128::from(numerator % denominator > 0);
    Some(i64::try_from(ceiling).unwrap_or(if ceiling < 0 { i64::MIN } else { i64::MAX }))
}

fn divisor(profile: &Profile, key: &str, default: u64) -> u64 {
    profile
        .int(key)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|&value| value != 0)
        .unwrap_or(default)
}

#[cfg(test)]
pub(crate) mod tests;
