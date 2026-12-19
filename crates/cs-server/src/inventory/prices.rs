//! Native ISV-140 price rules, also used when the script host falls back.

use cs_profile::Profile;
use cs_script::{DefaultRule, RuleSignature, Value};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Prices {
    sell_divisor: u64,
    repair_divisor: u64,
}

impl Default for Prices {
    fn default() -> Self {
        Self {
            sell_divisor: 4,
            repair_divisor: 2,
        }
    }
}

impl Prices {
    pub(crate) fn load(profile: &Profile) -> Self {
        let divisor = |key, default| {
            profile
                .int(key)
                .and_then(|v| u64::try_from(v).ok())
                .filter(|&v| v != 0)
                .unwrap_or(default)
        };
        let defaults = Self::default();
        Self {
            sell_divisor: divisor("shop.sell_divisor", defaults.sell_divisor),
            repair_divisor: divisor("repair.divisor", defaults.repair_divisor),
        }
    }

    pub(crate) fn buy(base: u64, tax: i16) -> Option<u64> {
        let factor = u128::try_from(i32::from(tax) + 100).ok()?;
        (u128::from(base) * factor / 100).try_into().ok()
    }

    pub(crate) fn sell(self, price: u64) -> u64 {
        (price / self.sell_divisor).max(u64::from(price > 0))
    }

    /// ISV-140's default `repair_price`: ⌈price × (M − durability) ÷ M × percent ÷ 100 ÷ `repair.divisor`⌉, signed
    /// (Q-2025): a durability above M (a `server_durability` can give one) quotes a negative price, whose ceiling is
    /// its truncation toward zero. None when M is 0 or the price does not fit an i64.
    pub(crate) fn repair(self, price: u64, max: u32, durability: u32, percent: u16) -> Option<i64> {
        let missing = i128::from(max) - i128::from(durability);
        let numerator = i128::from(price) * missing * i128::from(percent);
        let denominator = i128::from(max) * 100 * i128::from(self.repair_divisor);
        if denominator == 0 {
            return None;
        }
        let quotient = numerator / denominator;
        let ceiling = quotient + i128::from(numerator % denominator > 0);
        i64::try_from(ceiling).ok()
    }

    pub(crate) fn install(self, signatures: &mut [RuleSignature]) {
        for signature in signatures {
            signature.default = match signature.name.as_str() {
                "buy_price" => DefaultRule::new(|args| {
                    let [_, item, entry, tax] = args else {
                        return Value::Nil;
                    };
                    let base = entry
                        .field("price")
                        .as_ref()
                        .and_then(read_price)
                        .or_else(|| item.field("price").as_ref().and_then(read_price));
                    let tax = tax.as_int().and_then(|n| i16::try_from(n).ok());
                    price_value(base.zip(tax).and_then(|(base, tax)| Self::buy(base, tax)))
                }),
                "sell_price" => DefaultRule::new(move |args| {
                    let price = args.get(1).and_then(|item| item.field("price"));
                    price_value(price.as_ref().and_then(read_price).map(|price| self.sell(price)))
                }),
                "repair_price" => DefaultRule::new(move |args| {
                    let [_, item, instance, percent] = args else {
                        return Value::Nil;
                    };
                    let price = item.field("price").as_ref().and_then(read_price);
                    let max = item
                        .field("durability_max")
                        .and_then(|v| v.as_int())
                        .and_then(|v| u32::try_from(v).ok());
                    let durability = instance
                        .field("durability")
                        .and_then(|v| v.as_int())
                        .and_then(|v| u32::try_from(v).ok());
                    let percent = percent.as_int().and_then(|v| u16::try_from(v).ok());
                    price
                        .zip(max)
                        .zip(durability.zip(percent))
                        .and_then(|((price, max), (durability, percent))| {
                            self.repair(price, max, durability, percent)
                        })
                        .map_or(Value::Nil, Value::Int)
                }),
                _ => continue,
            };
        }
    }
}

pub(crate) fn read_price(value: &Value) -> Option<u64> {
    match value {
        Value::Int(value) => u64::try_from(*value).ok(),
        Value::Str(value) => value.parse().ok(),
        _ => None,
    }
}

/// A signed rule price (`repair_price`, Q-2025).
pub(crate) fn read_signed_price(value: &Value) -> Option<i64> {
    match value {
        Value::Int(value) => Some(*value),
        Value::Str(value) => value.parse().ok(),
        _ => None,
    }
}

fn price_value(price: Option<u64>) -> Value {
    price.map_or(Value::Nil, |price| {
        i64::try_from(price).map_or_else(|_| Value::Str(price.to_string()), Value::Int)
    })
}

#[cfg(test)]
mod tests {
    use super::Prices;

    /// ISV-140 (Q-2025): the default `repair_price` is signed. Below the maximum it rounds up; above it (a
    /// `server_durability` past `durability_max`) the price is negative, rounded toward zero, which is its ceiling.
    #[test]
    fn isv_140_q2025_repair_price_is_negative_above_the_maximum() {
        let prices = Prices::default();
        // 2,999 × (1,000 − 600) ÷ 1,000 × 100 ÷ 100 ÷ 2 = 599.8.
        assert_eq!(prices.repair(2_999, 1_000, 600, 100), Some(600));
        // 2,999 × (1,000 − 1,400) ÷ 1,000 × 100 ÷ 100 ÷ 2 = −599.8.
        assert_eq!(prices.repair(2_999, 1_000, 1_400, 100), Some(-599));
        // Exactly divisible both ways, and nothing missing.
        assert_eq!(prices.repair(3_000, 1_000, 1_400, 150), Some(-900));
        assert_eq!(prices.repair(3_000, 1_000, 1_000, 150), Some(0));
        // No maximum, no price.
        assert_eq!(prices.repair(3_000, 0, 1_400, 100), None);
    }
}
