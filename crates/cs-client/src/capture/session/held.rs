//! Q-2002 (REF-035): a start's `quests_held`, the quests the replay's server neither starts nor completes during the
//! session, whatever event would. The replay's server runs on the copy of the release that
//! holds a start's `[server]` values (Q-1905): there each held quest's row of the `quests` table offers nothing by
//! itself (`auto_offer` is `none`), and the server-only `quest_scripts` table has no row for it, so no automatic offer
//! starts it and none of its own scripts runs. The seeding gives it the record [`Start::held_records`] names, if any
//! (Q-2228, Q-2229), and no other.

use std::collections::{BTreeMap, BTreeSet};

use cs_engine::assets::Result;
use cs_formats::table::{
    ColumnDef, ColumnType, InputValue, KeyRef, NoResolver, RowInput, RowRef, ScalarType, Table, TableBuilder,
    Value,
};
use cs_server::content::ContentBundle;

use super::start::Start;
use crate::session::{
    messages::ServerMessage,
    npc::{QuestRecord, QuestStatus, QuestUpdateReason},
};

/// The quest table, role `both`.
pub(super) const QUESTS: &str = "quests";
/// The server-only table of each quest's offer, start, complete and abandon events.
pub(super) const QUEST_SCRIPTS: &str = "quest_scripts";
/// The `quests` column whose value makes the server offer or start a quest by itself.
const AUTO_OFFER: &str = "auto_offer";
/// The `auto_offer` value that offers nothing.
const NO_OFFER: &str = "none";

/// The start's held quests, checked against the release.
pub(super) struct Held {
    /// The held quests' IDs, as the start lists them.
    pub quests: Vec<u32>,
    /// A setup note per held quest.
    pub notes: Vec<String>,
}

/// The compiled asset ID of table `name`.
pub(super) fn asset(name: &str) -> String {
    format!("tables/{name}.cstbl")
}

/// The name of an enum value.
fn enum_name(value: Option<Value<'_>>) -> Option<&str> {
    match value? {
        Value::Enum { name, .. } => Some(name),
        _ => None,
    }
}

/// Q-2002: the start's `quests_held` checked against the release (`content`): each is a row of its `quests` table.
/// `None` when the start holds none.
pub(super) fn quests_held(content: &ContentBundle, start: &Start) -> Result<Option<Held>> {
    if start.quests_held.is_empty() {
        return Ok(None);
    }
    let quests = content.tables.get(QUESTS);
    let scripts = content.tables.get(QUEST_SCRIPTS);
    let note = start.quests_held_note().unwrap_or_default();
    let mut notes = Vec::new();
    for &id in &start.quests_held {
        let row = quests
            .and_then(|table| table.get(KeyRef::U32(id)))
            .ok_or_else(|| {
                format!(
                    "session.start.quests_held: quest {id} is no row of the release's quests table (Q-2002)"
                )
            })?;
        let offer = enum_name(row.get(AUTO_OFFER)).unwrap_or(NO_OFFER);
        let scripted = scripts.is_some_and(|table| table.get(KeyRef::U32(id)).is_some());
        notes.push(format!(
            "session.start.quests_held quest {id}: the replay's server neither starts nor completes it (auto_offer \
             {offer} held as {NO_OFFER}{}) (Q-2002): {note}",
            if scripted { ", its quest_scripts row dropped" } else { "" }
        ));
    }
    Ok(Some(Held {
        quests: start.quests_held.clone(),
        notes,
    }))
}

/// The table `bytes` rebuilt with the rows `keep` accepts, each cell as read unless `edit` gives it another value.
fn rebuild(
    bytes: &[u8],
    keep: impl Fn(&RowRef<'_>) -> bool,
    mut edit: impl FnMut(&RowRef<'_>, &ColumnDef) -> Option<InputValue>,
) -> Result<Vec<u8>> {
    let table = Table::from_bytes(bytes)?;
    let schema = table.schema();
    let mut builder = TableBuilder::<usize>::new(schema);
    for row in table.rows().filter(|row| keep(row)) {
        let mut input = RowInput::new(row.index());
        for (index, column) in schema.columns().iter().enumerate() {
            let cell = edit(&row, column)
                .unwrap_or_else(|| super::constants::input_value(&row.value(index).unwrap_or(Value::Null)));
            input.push(column.name.clone(), cell, None);
        }
        builder.push_row(input);
    }
    Ok(builder
        .finish(&NoResolver)
        .map_err(|error| format!("quest table rebuild failed: {error} (Q-2002)"))?
        .into_bytes())
}

/// Whether `row`'s key is one of the `held` quests.
fn is_held(row: &RowRef<'_>, held: &[u32]) -> bool {
    matches!(row.key(), KeyRef::U32(id) if held.contains(&id))
}

/// Q-2002: the `quests` table `bytes` rebuilt with each `held` quest's `auto_offer` set to `none`; every other cell
/// and row is kept as read. A held quest the table lacks, and an `auto_offer` column that has no `none`, are refused;
/// a table without the column offers nothing by itself and is kept as read.
pub(super) fn hold_offers(bytes: &[u8], held: &[u32]) -> Result<Vec<u8>> {
    let table = Table::from_bytes(bytes)?;
    if let Some(&id) = held.iter().find(|&&id| table.get(KeyRef::U32(id)).is_none()) {
        return Err(
            format!("session.start.quests_held: quest {id} is no row of the quests table (Q-2002)").into(),
        );
    }
    match table.schema().column(AUTO_OFFER).map(|column| &column.ty) {
        None => return Ok(bytes.to_vec()),
        Some(ColumnType::Scalar(ScalarType::Enum { values }))
            if values.iter().any(|value| value == NO_OFFER) => {}
        Some(_) => {
            return Err(format!(
                "session.start.quests_held: the quests table's {AUTO_OFFER} column has no {NO_OFFER:?} value (Q-2002)"
            )
            .into());
        }
    }
    rebuild(
        bytes,
        |_| true,
        |row, column| {
            (column.name == AUTO_OFFER && is_held(row, held)).then(|| InputValue::Str(NO_OFFER.to_owned()))
        },
    )
}

/// Q-2002: the `quest_scripts` table `bytes` rebuilt without the `held` quests' rows; every other row is kept as read.
pub(super) fn drop_scripts(bytes: &[u8], held: &[u32]) -> Result<Vec<u8>> {
    rebuild(bytes, |row| !is_held(row, held), |_, _| None)
}

/// Q-2002: the server loaded from the copy has each held quest with no automatic offer and no scripts.
pub(super) fn check(loaded: &ContentBundle, held: &Held) -> Result<()> {
    let quests = loaded.tables.get(QUESTS);
    let scripts = loaded.tables.get(QUEST_SCRIPTS);
    for &id in &held.quests {
        let offer = quests
            .and_then(|table| table.get(KeyRef::U32(id)))
            .map(|row| enum_name(row.get(AUTO_OFFER)).unwrap_or(NO_OFFER));
        if offer != Some(NO_OFFER) {
            return Err(format!(
                "session.start.quests_held: the replay's quests table gives quest {id} the automatic offer \
                 {offer:?}, not {NO_OFFER} (Q-2002)"
            )
            .into());
        }
        if scripts.is_some_and(|table| table.get(KeyRef::U32(id)).is_some()) {
            return Err(format!(
                "session.start.quests_held: the replay's quest_scripts table still has quest {id} (Q-2002)"
            )
            .into());
        }
    }
    Ok(())
}

/// What an update `reason` says made a quest's record, as far as the replay's client can tell.
fn cause(reason: QuestUpdateReason) -> &'static str {
    match reason {
        QuestUpdateReason::Start => {
            "a quest start: an automatic offer, a start request or an event's quest_start"
        }
        QuestUpdateReason::Step => "a step change",
        QuestUpdateReason::Ready => "the readiness check of its step's needs (ready)",
        QuestUpdateReason::Unready => "the readiness check of its step's needs (unready)",
        QuestUpdateReason::Complete => "a completion: a complete request or an event's quest_complete",
        QuestUpdateReason::Abandon => "an abandon",
        QuestUpdateReason::Set => "an event's quest_set",
        QuestUpdateReason::Gm => "a GM quest command",
    }
}

fn client_status(status: cs_storage::QuestStatus) -> QuestStatus {
    match status {
        cs_storage::QuestStatus::Available => QuestStatus::Available,
        cs_storage::QuestStatus::Active => QuestStatus::Active,
        cs_storage::QuestStatus::Ready => QuestStatus::Ready,
        cs_storage::QuestStatus::Done => QuestStatus::Done,
    }
}

/// Q-2002 (REF-035): watches the server's messages to the replay's client for a held quest's record: a
/// `QuestUpdate` of one, or a `QuestList` holding one other than the record the start seeds for it at its first step
/// (Q-2228, Q-2229). The first such record fails the run; the error names the
/// quest, what made the record (the update's reason, or the list), the session time and the client's last request.
/// The messages carry no server event or script ID, so the reason is the most specific cause the client sees.
#[derive(Debug, Default)]
pub(super) struct HeldWatch {
    quests: BTreeSet<u32>,
    /// Q-2228, Q-2229: the status of the record the start seeds for a held quest at its first step, which a
    /// `QuestList` may carry.
    seeded: BTreeMap<u32, QuestStatus>,
    /// The name of the last message the client sent, and the session time it was sent at.
    last_sent: Option<(String, Option<f64>)>,
    /// The first held record seen.
    found: Option<String>,
}

impl HeldWatch {
    /// Watches for the records of `quests`.
    pub fn hold(&mut self, quests: &[u32]) {
        self.quests.extend(quests);
    }

    /// Watches for the records of the start's held quests, but for the one its seeding gives each (Q-2228, Q-2229).
    pub fn hold_start(&mut self, start: &Start) {
        self.hold(&start.quests_held);
        self.seeded.extend(
            start
                .held_records()
                .into_iter()
                .map(|(quest, status)| (quest, client_status(status))),
        );
    }

    /// Whether any quest is held.
    pub fn active(&self) -> bool {
        !self.quests.is_empty()
    }

    /// The client sent the message `name` at session time `t`.
    pub fn sent(&mut self, name: &str, t: Option<f64>) {
        if self.active() {
            self.last_sent = Some((name.to_owned(), t));
        }
    }

    /// The client received `message` at session time `t`.
    pub fn received(&mut self, message: &ServerMessage, t: Option<f64>) {
        if self.found.is_some() || !self.active() {
            return;
        }
        let held = |record: &QuestRecord| self.quests.contains(&record.quest);
        let (record, made) = match message {
            ServerMessage::QuestUpdate {
                record,
                deleted,
                reason,
            } if held(record) => {
                let name = format!("{reason:?}").to_lowercase();
                let deleting = if *deleted { ", deleting it" } else { "" };
                (
                    record,
                    format!("a QuestUpdate with reason {name} ({}){deleting}", cause(*reason)),
                )
            }
            ServerMessage::QuestList { part, parts, records } => {
                let seeded = |record: &QuestRecord| {
                    record.step == 1 && self.seeded.get(&record.quest) == Some(&record.status)
                };
                match records.iter().find(|record| held(record) && !seeded(record)) {
                    Some(record) => (record, format!("a QuestList (part {part} of {parts})")),
                    None => return,
                }
            }
            _ => return,
        };
        let time = |t: Option<f64>| {
            t.map_or_else(
                || "before the session started".to_owned(),
                |t| format!("at {t:.3} s"),
            )
        };
        let last = self.last_sent.as_ref().map_or_else(
            || "the client had sent no request".to_owned(),
            |(name, at)| format!("the client's last request was {name} ({})", time(*at)),
        );
        self.found = Some(format!(
            "session.start.quests_held: quest {}'s record ({:?}, step {}) reached the replay's client {} \
             through {made}; {last} (Q-2002)",
            record.quest,
            record.status,
            record.step,
            time(t)
        ));
    }

    /// The run's error once a held quest's record has reached the client.
    pub fn check(&self) -> Result<()> {
        match &self.found {
            Some(error) => Err(error.clone().into()),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's schema of table `name`.
    fn schema(name: &str) -> cs_formats::table::Schema {
        cs_profile::engine::engine_tables()
            .unwrap()
            .get(name)
            .unwrap()
            .clone()
    }

    fn build(name: &str, rows: Vec<RowInput<()>>) -> Vec<u8> {
        let schema = schema(name);
        let mut builder = TableBuilder::<()>::new(&schema);
        for row in rows {
            assert!(builder.push_row(row));
        }
        builder.finish(&NoResolver).unwrap().into_bytes()
    }

    /// Three synthetic quests with refs, lists, records and text; `offers` gives each its `auto_offer`.
    fn quests(offers: [&str; 3]) -> Vec<u8> {
        let giver = |template: i128| {
            InputValue::List(vec![InputValue::record(vec![
                ("template".into(), InputValue::Int(template)),
                ("classes".into(), InputValue::List(vec![InputValue::Int(1)])),
                ("nations".into(), InputValue::List(vec![])),
            ])])
        };
        build(
            QUESTS,
            vec![
                RowInput::new(())
                    .with("id", 7)
                    .with("title", "test.quest_a")
                    .with("auto_offer", offers[0])
                    .with("level_min", 3)
                    .with("giver", giver(40)),
                RowInput::new(())
                    .with("id", 8)
                    .with("title", "test.quest_b")
                    .with("summary", "test.summary_b")
                    .with("auto_offer", offers[1])
                    .with("requires", InputValue::List(vec![InputValue::Int(7)]))
                    .with("offer_priority", 9),
                RowInput::new(())
                    .with("id", 9)
                    .with("title", "test.quest_c")
                    .with("auto_offer", offers[2])
                    .with("repeat", "daily"),
            ],
        )
    }

    fn scripts(ids: &[i128]) -> Vec<u8> {
        build(
            QUEST_SCRIPTS,
            ids.iter()
                .map(|&id| {
                    RowInput::new(())
                        .with("quest", id)
                        .with("start_event", 100 + id)
                        .with("complete_event", 200 + id)
                })
                .collect(),
        )
    }

    fn offer(bytes: &[u8], id: u32) -> String {
        let table = Table::from_bytes(bytes).unwrap();
        enum_name(table.get(KeyRef::U32(id)).unwrap().get(AUTO_OFFER))
            .unwrap()
            .to_owned()
    }

    /// Q-2002: a held quest's `auto_offer` becomes `none` and every other cell and row is kept: the rewritten table is
    /// the one built with that value, byte for byte, and holding nothing rebuilds the release's table unchanged.
    #[test]
    fn q2002_hold_offers_sets_only_the_held_rows_auto_offer_to_none() {
        let bytes = quests(["start", "popup", "start"]);
        assert_eq!(hold_offers(&bytes, &[]).unwrap(), bytes);
        let rewritten = hold_offers(&bytes, &[7, 8]).unwrap();
        assert_eq!(
            [7, 8, 9].map(|id| offer(&rewritten, id)),
            ["none", "none", "start"]
        );
        assert_eq!(rewritten, quests(["none", "none", "start"]));
        // A held quest that already offers nothing is kept as it was.
        let quiet = quests(["none", "popup", "start"]);
        assert_eq!(hold_offers(&quiet, &[7]).unwrap(), quiet);
    }

    /// Q-2002: a held quest the table lacks is refused.
    #[test]
    fn q2002_hold_offers_refuses_a_quest_the_table_lacks() {
        let error = hold_offers(&quests(["start", "popup", "start"]), &[7, 12])
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "session.start.quests_held: quest 12 is no row of the quests table (Q-2002)"
        );
    }

    /// Q-2002: the held quests' `quest_scripts` rows are dropped and every other row is kept, byte for byte.
    #[test]
    fn q2002_drop_scripts_drops_only_the_held_rows() {
        let bytes = scripts(&[7, 8, 9]);
        assert_eq!(drop_scripts(&bytes, &[]).unwrap(), bytes);
        let dropped = drop_scripts(&bytes, &[7, 9]).unwrap();
        assert_eq!(dropped, scripts(&[8]));
        let table = Table::from_bytes(&dropped).unwrap();
        assert_eq!(
            table.get(KeyRef::U32(8)).and_then(|row| row.get("start_event")),
            Some(Value::UInt(108))
        );
        // A held quest with no scripts drops nothing.
        assert_eq!(drop_scripts(&bytes, &[12]).unwrap(), bytes);
    }

    fn record(quest: u32) -> QuestRecord {
        QuestRecord {
            quest,
            status: crate::session::npc::QuestStatus::Active,
            step: 1,
            variant: 0,
            counters: vec![0; 4],
            completions: 0,
            completed_at: None,
        }
    }

    fn update(quest: u32, reason: QuestUpdateReason) -> ServerMessage {
        ServerMessage::QuestUpdate {
            record: record(quest),
            deleted: false,
            reason,
        }
    }

    /// Q-2002: a held quest's `QuestUpdate` fails the run, naming the quest, the update's reason, the session time and
    /// the client's last request; another quest's update, and any record with nothing held, pass.
    #[test]
    fn q2002_held_watch_fails_on_a_held_quests_update() {
        let mut watch = HeldWatch::default();
        watch.received(&update(91, QuestUpdateReason::Start), Some(1.0));
        assert!(watch.check().is_ok(), "nothing held");
        watch.hold(&[91]);
        watch.received(&update(92, QuestUpdateReason::Start), Some(1.0));
        assert!(watch.check().is_ok());
        watch.sent("QuestRequest", Some(2.25));
        watch.received(&update(91, QuestUpdateReason::Set), Some(2.5));
        assert_eq!(
            watch.check().unwrap_err().to_string(),
            "session.start.quests_held: quest 91's record (Active, step 1) reached the replay's client at 2.500 s \
             through a QuestUpdate with reason set (an event's quest_set); the client's last request was \
             QuestRequest (at 2.250 s) (Q-2002)"
        );
        // The first held record is the one named.
        watch.received(&update(91, QuestUpdateReason::Complete), Some(3.0));
        assert!(watch.check().unwrap_err().to_string().contains("reason set"));
    }

    /// Q-2228, Q-2229: a `QuestList` may carry the record the start seeds for a held quest (its status at step 1);
    /// another status or step of it still fails the run, and so does any `QuestUpdate` of it.
    #[test]
    fn q2228_held_watch_lets_the_seeded_record_through_a_quest_list() {
        let list = |quest, status, step| ServerMessage::QuestList {
            part: 0,
            parts: 1,
            records: vec![QuestRecord {
                status,
                step,
                ..record(quest)
            }],
        };
        let seeded = || {
            let mut watch = HeldWatch::default();
            watch.hold(&[91, 7]);
            watch.seeded.insert(91, QuestStatus::Active);
            watch
        };
        let mut watch = seeded();
        watch.received(&list(91, QuestStatus::Active, 1), Some(2.5));
        assert!(watch.check().is_ok());
        for (quest, status, step) in [
            (91, QuestStatus::Done, 1),
            (91, QuestStatus::Active, 2),
            (7, QuestStatus::Active, 1),
        ] {
            let mut watch = seeded();
            watch.received(&list(quest, status, step), Some(2.5));
            assert!(watch.check().is_err(), "{quest} {status:?} {step}");
        }
        let mut watch = seeded();
        watch.received(&update(91, QuestUpdateReason::Set), Some(3.0));
        assert!(watch.check().is_err());
    }

    /// Q-2002: a `QuestList` holding a held quest's record fails the run too, before the session clock starts and
    /// before the client has sent anything; a list without one passes.
    #[test]
    fn q2002_held_watch_fails_on_a_quest_list_holding_a_held_quest() {
        let mut watch = HeldWatch::default();
        watch.hold(&[91, 7]);
        let list = |records| ServerMessage::QuestList {
            part: 1,
            parts: 2,
            records,
        };
        watch.received(&list(vec![record(5), record(6)]), None);
        assert!(watch.check().is_ok());
        watch.received(&list(vec![record(5), record(7)]), None);
        assert_eq!(
            watch.check().unwrap_err().to_string(),
            "session.start.quests_held: quest 7's record (Active, step 1) reached the replay's client before the \
             session started through a QuestList (part 1 of 2); the client had sent no request (Q-2002)"
        );
    }
}
