//! NQS-020–022 event-set declarations. These assets describe operations for a separate consumer.

use std::{collections::BTreeSet, fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, IgnoredAny, SeqAccess, Visitor},
};
use toml::Table;

mod operations;
mod references;

pub use references::Reference;

pub const SUFFIX: &str = ".csevt";
pub const GLOBAL_ID: &str = "events/global.csevt";
pub const FORMAT_VERSION: u32 = 1;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_EVENTS: usize = 65_536;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("event set exceeds {MAX_BYTES} bytes")]
    Size,
    #[error("invalid event TOML: {0}")]
    Read(#[from] toml::de::Error),
    #[error("cannot write event TOML: {0}")]
    Write(#[from] toml::ser::Error),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSet {
    pub format: u32,
    #[serde(rename = "event", deserialize_with = "bounded::<_, _, MAX_EVENTS>")]
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: u32,
    #[serde(
        default,
        rename = "when",
        deserialize_with = "bounded::<_, _, 32>",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub conditions: Vec<Table>,
    #[serde(
        default,
        rename = "do",
        deserialize_with = "bounded::<_, _, 64>",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub actions: Vec<Table>,
    #[serde(rename = "else", skip_serializing_if = "Option::is_none")]
    pub otherwise: Option<u32>,
}

fn bounded<'de, D, T, const N: usize>(de: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Bounded<T, const N: usize>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Bounded<T, N> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "at most {N} entries")
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut entries = Vec::new();
            while entries.len() < N {
                let Some(entry) = seq.next_element()? else {
                    return Ok(entries);
                };
                entries.push(entry);
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(de::Error::invalid_length(N + 1, &self));
            }
            Ok(entries)
        }
    }

    de.deserialize_seq(Bounded::<T, N>(PhantomData))
}

impl EventSet {
    pub fn from_slice(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Size);
        }
        let set: Self = toml::from_slice(bytes)?;
        set.check()?;
        Ok(set)
    }

    pub fn to_toml(&self) -> Result<String, Error> {
        self.check()?;
        let text = toml::to_string(self)?;
        if text.len() > MAX_BYTES {
            return Err(Error::Size);
        }
        Ok(text)
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.format != FORMAT_VERSION || self.events.len() > MAX_EVENTS {
            return Err(Error::Invalid(format!(
                "expected format 1 and at most {MAX_EVENTS} events"
            )));
        }

        let mut ids = BTreeSet::new();
        for event in &self.events {
            if !ids.insert(event.id) {
                return Err(Error::Invalid(format!("duplicate event {}", event.id)));
            }
            if event.conditions.len() > 32 || event.actions.len() > 64 {
                return Err(Error::Invalid(format!(
                    "event {}: too many conditions or actions",
                    event.id
                )));
            }
            for (name, list, action) in [("when", &event.conditions, false), ("do", &event.actions, true)] {
                for (index, operation) in list.iter().enumerate() {
                    operations::check(operation, action, 0).map_err(|error| {
                        Error::Invalid(format!("event {} {name}[{index}]: {error}", event.id))
                    })?;
                }
            }
        }
        Ok(())
    }
}

pub fn validate(bytes: &[u8]) -> Result<(), Error> {
    EventSet::from_slice(bytes).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] = include_bytes!("../../fuzz/corpus/events_parse/example");

    #[test]
    fn event_set_round_trip() {
        let set = EventSet::from_slice(SAMPLE).unwrap();
        assert_eq!(
            EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
            set
        );
        validate(b"format = 1\nevent = []").unwrap();
    }

    #[test]
    fn rejects_malformed_and_oversized_sets() {
        assert!(matches!(validate(&vec![b' '; MAX_BYTES + 1]), Err(Error::Size)));
        assert!(validate(b"format = 1\n[[event]]\nid = 1\ndo = [{ op =").is_err());
        for bad in [
            "id = 1\n[[event]]\nid = 1",
            "id = 1\nextra = true",
            "id = 1\ndo = [{op = 'walk'}]",
            "id = 1\ndo = [{op = 'stop', extra = true}]",
            "id = 1\nwhen = [{op = 'level', min = 4, max = 3}]",
            "id = 1\ndo = [{op = 'quest_counter', quest = 2, index = 4, add = 1}]",
        ] {
            assert!(
                validate(format!("format = 1\n[[event]]\n{bad}").as_bytes()).is_err(),
                "{bad}"
            );
        }
    }

    /// specs/48 NQS-022: `say` and `menu` take `sound` (u32, default 0).
    #[test]
    fn say_and_menu_take_a_u32_sound() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        for good in [
            "{op = 'say', text = 'a.b', sound = 0}",
            "{op = 'say', text = 'a.b', sound = 4294967295}",
            "{op = 'menu', text = 'a.b', choices = [], sound = 0}",
            "{op = 'menu', text = 'a.b', choices = [{label = 'a.c'}], sound = 4294967295}",
        ] {
            let set = EventSet::from_slice(event(good).as_bytes()).unwrap();
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{good}"
            );
        }
        for bad in [
            "{op = 'say', text = 'a.b', sound = -1}",
            "{op = 'say', text = 'a.b', sound = 4294967296}",
            "{op = 'say', text = 'a.b', sound = 'bell'}",
            "{op = 'say', text = 'a.b', sound = 1.5}",
            "{op = 'menu', text = 'a.b', choices = [], sound = -1}",
            "{op = 'menu', text = 'a.b', choices = [], sound = 4294967296}",
            "{op = 'menu', text = 'a.b', choices = [], sound = true}",
        ] {
            assert!(validate(event(bad).as_bytes()).is_err(), "{bad}");
        }
    }

    /// specs/48 NQS-022 (Q-2070): `say` and `menu` take `pages`, at most 7 string IDs (NQP-029).
    #[test]
    fn say_and_menu_take_at_most_seven_pages() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        let seven = "['p.a', 'p.b', 'p.c', 'p.d', 'p.e', 'p.f', 'p.g']";
        for good in [
            "{op = 'say', text = 'a.b', pages = []}".to_owned(),
            "{op = 'say', text = 'a.b', pages = ['a.c']}".to_owned(),
            format!("{{op = 'say', text = 'a.b', pages = {seven}}}"),
            format!("{{op = 'menu', text = 'a.b', choices = [{{label = 'a.c'}}], pages = {seven}}}"),
        ] {
            let set =
                EventSet::from_slice(event(&good).as_bytes()).unwrap_or_else(|e| panic!("{good}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{good}"
            );
        }
        let eight = "['p.a', 'p.b', 'p.c', 'p.d', 'p.e', 'p.f', 'p.g', 'p.h']";
        for bad in [
            format!("{{op = 'say', text = 'a.b', pages = {eight}}}"),
            format!("{{op = 'menu', text = 'a.b', choices = [], pages = {eight}}}"),
            "{op = 'say', text = 'a.b', pages = 'a.c'}".to_owned(),
            "{op = 'say', text = 'a.b', pages = [1]}".to_owned(),
            "{op = 'menu', text = 'a.b', choices = [], pages = ['not an id']}".to_owned(),
        ] {
            assert!(validate(event(&bad).as_bytes()).is_err(), "{bad}");
        }
    }

    /// specs/48 NQS-021 (Q-2075): `random` accepts `from` above `to` (WLD-110's `rand` swaps the ends), and
    /// still requires all three integers.
    #[test]
    fn q2075_random_accepts_reversed_ends() {
        let event = |when: &str| format!("format = 1\n[[event]]\nid = 1\nwhen = [{when}]\ndo = []");
        for when in [
            "{op = 'random', from = 100, to = 1, lt = 50}",
            "{op = 'random', from = -2, to = -5, lt = 0}",
            "{op = 'random', from = 1, to = 100, lt = 50}",
        ] {
            let text = event(when);
            let set = EventSet::from_slice(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set
            );
        }
        for when in [
            "{op = 'random', from = 100, to = 1}",
            "{op = 'random', from = 'a', to = 1, lt = 50}",
            "{op = 'level', min = 3, max = 2}",
        ] {
            let text = event(when);
            assert!(validate(text.as_bytes()).is_err(), "{text}");
        }
    }

    /// specs/48 (Q-2074): `free_places` takes an optional u16 `min` and `max` in order, `reset` takes `kind`
    /// (`skills` or `stats`), and `var`/`set_var` take a `session.` name.
    #[test]
    fn q2074_free_places_reset_and_session_variables() {
        let event = |when: &str, action: &str| {
            format!("format = 1\n[[event]]\nid = 1\nwhen = [{when}]\ndo = [{action}]")
        };
        let reset = "{op = 'reset', kind = 'skills'}";
        for (when, action) in [
            ("{op = 'free_places', min = 1}", reset),
            (
                "{op = 'free_places', min = 2, max = 28}",
                "{op = 'reset', kind = 'stats'}",
            ),
            ("{op = 'free_places'}", reset),
            (
                "{op = 'var', name = 'session.dice', min = 1, max = 6}",
                "{op = 'set_var', name = 'session.dice', value = 3}",
            ),
        ] {
            let text = event(when, action);
            let set = EventSet::from_slice(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{text}"
            );
        }
        for (when, action) in [
            ("{op = 'free_places', min = 3, max = 2}", reset),
            ("{op = 'free_places', min = -1}", reset),
            ("{op = 'free_places', min = 65536}", reset),
            ("{op = 'free_places', count = 1}", reset),
            ("{op = 'free_places', min = 1}", "{op = 'reset'}"),
            ("{op = 'free_places', min = 1}", "{op = 'reset', kind = 'clan'}"),
            (
                "{op = 'free_places', min = 1}",
                "{op = 'reset', kind = 'skills', price = 0}",
            ),
        ] {
            let text = event(when, action);
            assert!(validate(text.as_bytes()).is_err(), "{text}");
        }
    }

    /// specs/48 (Q-2079): `fits` takes one `item` with an optional `count`, or `items`, a list of 1 to 8
    /// `{ item, count }` tables, never both.
    #[test]
    fn q2079_fits_takes_one_item_or_a_list_of_items() {
        let event = |when: &str| format!("format = 1\n[[event]]\nid = 1\nwhen = [{when}]\ndo = []");
        let eight = (1..=8)
            .map(|item| format!("{{item = {item}, count = 2}}"))
            .collect::<Vec<_>>()
            .join(", ");
        for when in [
            "{op = 'fits', item = 7}".to_owned(),
            "{op = 'fits', item = 7, count = 3}".to_owned(),
            "{op = 'fits', items = [{item = 7, count = 1}]}".to_owned(),
            "{op = 'fits', items = [{item = 7, count = 9000}, {item = 8, count = 1}], not = true}".to_owned(),
            format!("{{op = 'fits', items = [{eight}]}}"),
        ] {
            let text = event(&when);
            let set = EventSet::from_slice(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{text}"
            );
        }
        for when in [
            "{op = 'fits'}".to_owned(),
            "{op = 'fits', count = 3}".to_owned(),
            "{op = 'fits', items = []}".to_owned(),
            "{op = 'fits', item = 7, items = [{item = 8, count = 1}]}".to_owned(),
            "{op = 'fits', items = [{item = 7, count = 1}], count = 2}".to_owned(),
            "{op = 'fits', items = [{item = 7}]}".to_owned(),
            "{op = 'fits', items = [{item = 7, count = 0}]}".to_owned(),
            "{op = 'fits', items = [{item = -1, count = 1}]}".to_owned(),
            "{op = 'fits', items = [{item = 7, count = 1, slot = 2}]}".to_owned(),
            "{op = 'fits', items = [7]}".to_owned(),
            format!("{{op = 'fits', items = [{eight}, {{item = 9, count = 1}}]}}"),
        ] {
            let text = event(&when);
            assert!(validate(text.as_bytes()).is_err(), "{text}");
        }
    }

    /// specs/48 (Q-1933): `name_change` takes `kind` (`character` or `clan`) and an optional `item` (u32).
    #[test]
    fn name_change_takes_a_kind_and_an_optional_item() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        for good in [
            "{op = 'name_change', kind = 'character'}",
            "{op = 'name_change', kind = 'clan'}",
            "{op = 'name_change', kind = 'character', item = 800032000}",
            "{op = 'name_change', kind = 'character', item = 4294967295, on_fail = 'continue'}",
        ] {
            let set =
                EventSet::from_slice(event(good).as_bytes()).unwrap_or_else(|e| panic!("{good}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{good}"
            );
        }
        for bad in [
            "{op = 'name_change'}",
            "{op = 'name_change', kind = 'account'}",
            "{op = 'name_change', kind = 'character', item = -1}",
            "{op = 'name_change', kind = 'character', item = 4294967296}",
            "{op = 'name_change', kind = 'character', item = 'scroll'}",
            "{op = 'name_change', kind = 'character', count = 1}",
        ] {
            assert!(validate(event(bad).as_bytes()).is_err(), "{bad}");
        }
    }

    /// specs/48: `give_money`, `take_money` and `give_experience` each take one `amount` (u64).
    #[test]
    fn money_and_experience_actions_take_a_u64_amount() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        for op in ["give_money", "take_money", "give_experience"] {
            for good in [0, 1, i64::MAX] {
                let action = format!("{{op = '{op}', amount = {good}}}");
                validate(event(&action).as_bytes()).unwrap_or_else(|e| panic!("{action}: {e:?}"));
            }
            for bad in ["amount = -1", "amount = 'ten'", "amount = 1.5", "count = 1"] {
                let action = format!("{{op = '{op}', {bad}}}");
                assert!(validate(event(&action).as_bytes()).is_err(), "{action}");
            }
        }
    }

    /// specs/48 NQS-022 (Q-2193): `national_points` takes an i32 `amount`; `take_item` takes
    /// `whole_place` and `for` (`self`, `party`, `party_all`); `teleport` takes `for` (`self`,
    /// `party`, `clan`) and, with `clan` only, a non-empty `for_zones` of zone IDs.
    #[test]
    fn nqs_022_q2193_national_points_and_member_targets() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        for good in [
            "{op = 'national_points', amount = 0}",
            "{op = 'national_points', amount = -2147483648}",
            "{op = 'national_points', amount = 2147483647, on_fail = 'continue'}",
            "{op = 'take_item', item = 5, whole_place = true}",
            "{op = 'take_item', item = 5, count = 2, whole_place = false, for = 'self'}",
            "{op = 'take_item', item = 5, for = 'party'}",
            "{op = 'take_item', item = 5, areas = 'carried', whole_place = true, for = 'party_all'}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'self'}",
            "{op = 'teleport', warp = 3, for = 'party'}",
            "{op = 'teleport', zone = 2, position = [1.0, 0.0, 1.0], for = 'clan'}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'clan', for_zones = [1, 65535]}",
        ] {
            let set =
                EventSet::from_slice(event(good).as_bytes()).unwrap_or_else(|e| panic!("{good}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{good}"
            );
        }
        for bad in [
            "{op = 'national_points'}",
            "{op = 'national_points', amount = 2147483648}",
            "{op = 'national_points', amount = -2147483649}",
            "{op = 'national_points', amount = 1.5}",
            "{op = 'national_points', amount = 1, count = 1}",
            "{op = 'take_item', item = 5, whole_place = 1}",
            "{op = 'take_item', item = 5, for = 'clan'}",
            "{op = 'take_item', item = 5, for = 'party', for_zones = [1]}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'party_all'}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'world'}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for_zones = [1]}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'party', for_zones = [1]}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'clan', for_zones = []}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'clan', for_zones = [65536]}",
            "{op = 'teleport', position = [1.0, 0.0, 1.0], for = 'clan', for_zones = 1}",
        ] {
            assert!(validate(event(bad).as_bytes()).is_err(), "{bad}");
        }
    }

    /// specs/48 NQS-022 (Q-2213): `clan_tier` takes a u8 `tier` and the optional bools
    /// `leave_alliance` and `clear_cloak`; a bad `tier` type or an unknown field is refused.
    #[test]
    fn nqs_022_q2213_clan_tier_parses_its_fields() {
        let event = |action: &str| format!("format = 1\n[[event]]\nid = 1\ndo = [{action}]");
        for good in [
            "{op = 'clan_tier', tier = 2}",
            "{op = 'clan_tier', tier = 0, leave_alliance = false, clear_cloak = false}",
            "{op = 'clan_tier', tier = 255, leave_alliance = true, clear_cloak = true}",
            "{op = 'clan_tier', tier = 2, clear_cloak = true, on_fail = 'continue'}",
        ] {
            let set =
                EventSet::from_slice(event(good).as_bytes()).unwrap_or_else(|e| panic!("{good}: {e:?}"));
            assert_eq!(
                EventSet::from_slice(set.to_toml().unwrap().as_bytes()).unwrap(),
                set,
                "{good}"
            );
        }
        for bad in [
            "{op = 'clan_tier'}",
            "{op = 'clan_tier', tier = 256}",
            "{op = 'clan_tier', tier = -1}",
            "{op = 'clan_tier', tier = '2'}",
            "{op = 'clan_tier', tier = 2.0}",
            "{op = 'clan_tier', tier = 2, leave_alliance = 1}",
            "{op = 'clan_tier', tier = 2, clear_cloak = 'yes'}",
            "{op = 'clan_tier', tier = 2, cloak = 0}",
            "{op = 'clan_tier', tier = 2, for = 'clan'}",
        ] {
            assert!(validate(event(bad).as_bytes()).is_err(), "{bad}");
        }
    }
}
