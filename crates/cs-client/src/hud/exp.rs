//! Experience, level changes and the first SelfStats after a level change.

use cs_formats::{
    strings::format::Value,
    table::{KeyRef, Table, Value as Column},
};
use cs_profile::{Profile, engine::hud::HudString};

use super::{Line, Text};
use crate::session::messages::LevelExperience;

#[derive(Debug, Clone, Copy)]
pub(super) struct Experience {
    pub value: u64,
    pub next: u64,
    level_changed: bool,
}

impl Experience {
    pub fn new(value: u64, next: u64) -> Self {
        Self {
            value,
            next,
            level_changed: false,
        }
    }

    pub fn update(&mut self, value: u64, text: Text<'_>, colour: u32) -> (bool, Option<Line>) {
        let skip = std::mem::take(&mut self.level_changed);
        let previous = std::mem::replace(&mut self.value, value);
        let changed = value != previous;
        let line =
            (changed && !skip).then(|| difference(text, value > previous, value.abs_diff(previous), colour));
        (changed, line)
    }

    /// HUD-181: a level change from `levels.0` to `levels.1` prints the change in the character's total experience
    /// and stores the new experience and experience_next.
    pub fn level_change(
        &mut self,
        levels: (u16, u16),
        own: Option<LevelExperience>,
        rows: LevelRows<'_>,
        text: Text<'_>,
        colour: u32,
    ) -> Option<Line> {
        self.level_changed = true;
        own.map(|own| {
            let (old, new) = levels;
            let amount = rows.change(
                old,
                new,
                (self.value, self.next),
                (own.experience, own.experience_next),
            );
            self.value = own.experience;
            self.next = own.experience_next;
            difference(text, new > old, amount, colour)
        })
    }

    pub fn percent(self) -> f64 {
        if self.next == 0 {
            0.0
        } else {
            self.value as f64 / self.next as f64 * 100.0
        }
    }
}

/// WLD-094's `level.experience_mode` and the `levels` rows, as HUD-181 reads them from the package.
#[derive(Clone, Copy)]
pub(super) struct LevelRows<'a> {
    per_level: bool,
    table: Option<&'a Table>,
}

impl<'a> LevelRows<'a> {
    pub fn new(profile: &Profile, table: Option<&'a Table>) -> Self {
        Self {
            per_level: profile.str("level.experience_mode") == Some("per_level"),
            table,
        }
    }

    /// A level's `levels` row; 0 for a level without one.
    fn row(self, level: u16) -> u64 {
        self.table
            .and_then(|table| table.get(KeyRef::U32(u32::from(level))))
            .and_then(|row| match row.get("experience") {
                Some(Column::UInt(experience)) => Some(experience),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// HUD-181 (Q-1921): the change in total experience from `old` (level, experience and experience_next) to
    /// `new`. Cumulative: the difference of the totals. Per level: the remainder of the level left, the experience
    /// within the level reached and the rows of every level strictly between.
    fn change(self, old: u16, new: u16, (old_value, old_next): (u64, u64), (value, next): (u64, u64)) -> u64 {
        if !self.per_level {
            return value.abs_diff(old_value);
        }
        let between: u128 = (old.min(new).saturating_add(1)..old.max(new))
            .map(|level| u128::from(self.row(level)))
            .sum();
        let (threshold, start, end) = if new > old {
            (old_next, value, old_value)
        } else {
            (next, old_value, value)
        };
        let total = (u128::from(threshold) + u128::from(start) + between).saturating_sub(u128::from(end));
        u64::try_from(total).unwrap_or(u64::MAX)
    }
}

fn difference(text: Text<'_>, gained: bool, amount: u64, colour: u32) -> Line {
    let id = if gained {
        HudString::ExpGained
    } else {
        HudString::ExpLost
    };
    Line {
        text: text.hud(id, &[("amount", Value::UInt(amount))]),
        colour,
    }
}
