//! The world session's own handling (TST-045 rotation 16): what it answers while a departure's
//! final save waits for storage (SES-015, SRV-011), and what it loads at selection (ISV-022,
//! ISV-018, NQS-046).

use std::collections::BTreeMap;
use std::time::Duration;

use cs_bot::proto::{
    ClientMessage, CreateCharacter, CreateCharacterReason, DeleteCharacter, DeleteCharacterReason, FriendAdd,
    FriendStatus, InventoryRequest, LootOpen, MoveInput, MoveMode, ReturnToCharacterSelect, SelectCharacter,
    ServerMessage,
};
use cs_storage::{GmLevel, QuestStatus};
use tokio::time::timeout;

use super::quests::{seed_player, small_content, stored};
use super::{Content, Harness, Seed, Timed, WATCHDOG, World, instance, until};

/// SES-015, SRV-011, on a database file: a `ReturnToCharacterSelect` whose save meets busy
/// storage keeps retrying it, and character selection opens only with the refreshed
/// `CharacterList`. Until then the session stays open and answers the requests of
/// `character_select`: a creation or a deletion is refused `not_allowed` (and changes nothing),
/// and a selection is ignored.
#[tokio::test]
async fn ses_015_requests_while_the_return_save_waits_are_refused_not_allowed() {
    let _timed = Timed::start("ses_015_saving");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let world = World::start_on_file(
        Content::new(),
        |config| {
            config.worlds[0].save_retry.initial = Duration::from_millis(30);
            config.storage.busy_timeout = Duration::from_millis(30);
            // A busy write fails back to the session at once, which retries it (SRV-011).
            config.storage.task.max_write_retries = 0;
        },
        &db,
    )
    .await;
    let account = world.account("Saver", GmLevel::Player).await;
    let saver = world.character(account, Seed::new("Saver")).await;
    let spare = world
        .character(
            account,
            Seed {
                slot: 1,
                ..Seed::new("Spare")
            },
        )
        .await;
    let (mut bot, _, _) = world.join("Saver", saver).await;

    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    // A move sent behind the return is dropped and counted once the session has left the world
    // (SES-030); the requests of `character_select` go only after that, and reach a session
    // that is waiting to retry the save.
    let stale = world.server().stale_world_requests();
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    bot.send(ClientMessage::MoveInput(MoveInput {
        seq: 1,
        tick: u32::MAX,
        position: [6.0, 0.0, 4.2],
        heading: 0.0,
        mode: MoveMode::Walk,
        speed: None,
    }))
    .unwrap();
    timeout(WATCHDOG, async {
        while world.server().stale_world_requests() == stale {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the move behind the return was not counted");
    bot.send(ClientMessage::CreateCharacter(CreateCharacter {
        slot: 2,
        name: "Newcomer".into(),
        nation: 1,
        race: 1,
        class: 1,
        appearance: vec![],
        stats: vec![],
    }))
    .unwrap();
    bot.send(ClientMessage::DeleteCharacter(DeleteCharacter {
        id: spare.0,
        confirm_name: "Spare".into(),
    }))
    .unwrap();
    bot.send(ClientMessage::SelectCharacter(SelectCharacter { id: spare.0 }))
        .unwrap();
    let created = until(&mut bot, |message| {
        matches!(message, ServerMessage::CreateCharacterResult(_))
    })
    .await;
    match created.last() {
        Some(ServerMessage::CreateCharacterResult(result)) => {
            assert_eq!(result.result, CreateCharacterReason::NotAllowed);
            assert!(result.summary.is_none());
        }
        other => panic!("{other:?}"),
    }
    let deleted = until(&mut bot, |message| {
        matches!(message, ServerMessage::DeleteCharacterResult(_))
    })
    .await;
    match deleted.last() {
        Some(ServerMessage::DeleteCharacterResult(result)) => {
            assert_eq!(result.result, DeleteCharacterReason::NotAllowed);
        }
        other => panic!("{other:?}"),
    }

    busy.execute_batch("ROLLBACK").unwrap();
    let rest = until(&mut bot, |message| {
        matches!(message, ServerMessage::CharacterList(_))
    })
    .await;
    assert!(
        !rest
            .iter()
            .any(|message| matches!(message, ServerMessage::EnterWorld(_))),
        "the selection while saving was taken: {rest:?}"
    );
    let Some(ServerMessage::CharacterList(list)) = rest.last() else {
        unreachable!()
    };
    let names: Vec<_> = list
        .slots
        .iter()
        .map(|slot| slot.as_ref().map(|summary| summary.name.clone()))
        .collect();
    assert_eq!(
        names[..3],
        [Some("Saver".to_owned()), Some("Spare".to_owned()), None]
    );
    // Selection is open again.
    let entered = bot.select_character(spare.0).await.unwrap();
    bot.zone_ready(entered.zone).await.unwrap();
    world.end().await;
}

/// ISV-022: carried money lies in 0 – `inventory.money_max`. A character stored with more is
/// loaded with the maximum: its entry's `Inventory` carries it, and so does the save when it
/// leaves; a character stored with exactly the maximum keeps it.
#[tokio::test]
async fn isv_022_money_stored_above_the_maximum_is_loaded_as_the_maximum() {
    let _timed = Timed::start("isv_022_load_clamp");
    let world = World::start(Content::new().part("items", "[inventory]\nmoney_max=10")).await;
    for (name, stored) in [("Hoarder", 25), ("Filled", 10)] {
        let id = world.player(Seed::new(name).money(stored)).await;
        let (mut bot, _, entry) = world.join(name, id).await;
        assert_eq!(
            entry.inventory.as_ref().map(|inventory| inventory.money),
            Some(10),
            "{name}"
        );
        bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
            .unwrap();
        until(&mut bot, |message| {
            matches!(message, ServerMessage::CharacterList(_))
        })
        .await;
        assert_eq!(world.saved(id).await.money, 10, "{name}");
    }
    world.end().await;
}

/// Quest 70's one step needs 20 money (kept), quest 71's one item 501; both are `auto_ready`.
/// Carried money is at most 10.
fn needs_content() -> Content {
    small_content(
        "",
        "",
        "[[row]]\nid=70\ntitle='test.quest'\n[[row]]\nid=71\ntitle='test.quest'",
        "[[row]]\nquest=70\nstep=1\nvariant=0\nneeds=[{kind='money',count=20,consume=false}]\n\
         [[row]]\nquest=71\nstep=1\nvariant=0\nneeds=[{kind='item',item=501,count=1}]",
    )
    .file(
        "profile/profile.toml",
        "name='synthetic'\nversion='1.0.0'\nprofile_api='3.0'\n[parts]\nvalues=['looks','quests_party','items']",
    )
    .file("profile/items.toml", "[inventory]\nmoney_max=10")
}

/// NQS-046, ISV-018, ISV-022: a selection that changes what the character carries re-checks its
/// `auto_ready` steps and saves the result before `EnterWorld`. Money clamped to
/// `inventory.money_max` unmeets a money need, and an instance that expired unmeets an item need:
/// each `ready` step is saved `active`, with the clamped money.
#[tokio::test]
async fn nqs_046_a_selection_that_clamps_money_or_expires_a_need_saves_the_step_active() {
    let _timed = Timed::start("nqs_046_selection");
    let world = World::start(needs_content()).await;
    let now = world.storage_now();
    world.server().set_item_expiry_time_for_test(now);
    let ready = |quest| BTreeMap::from([(quest, stored(QuestStatus::Ready, 1, 0, None))]);

    let clamped = seed_player(&world, "Clamped", 1, ready(70)).await;
    let mut state = world.saved(clamped).await;
    state.money = 25;
    world
        .storage()
        .save_character_state(clamped, state)
        .unwrap()
        .await
        .unwrap();
    let expired = seed_player(&world, "Expired", 1, ready(71)).await;
    let mut state = world.saved(expired).await;
    let mut slot = instance(1, 0, 90, 501, 1);
    slot.item.expires = Some(u64::try_from(now - 10).unwrap());
    state.inventory = vec![slot].into();
    world
        .storage()
        .save_character_state(expired, state)
        .unwrap()
        .await
        .unwrap();

    for (name, id, quest, money) in [("Clamped", clamped, 70, 10), ("Expired", expired, 71, 0)] {
        let (mut bot, _) = world.world_session(name).await;
        bot.select_character(id.0).await.unwrap();
        let saved = world.saved(id).await;
        assert_eq!(saved.events.quests[&quest].status, QuestStatus::Active, "{name}");
        assert_eq!(saved.money, money, "{name}");
        assert!(saved.inventory.is_empty(), "{name}");
    }
    world.end().await;
}

/// SRV-011, SES-015, on a database file: only a save that can succeed later is retried. A
/// return whose save storage refuses outright (here a trigger that rejects every character
/// update) is logged and given up at once, well inside the retry budget, and the refreshed
/// `CharacterList` follows; the character can be selected again.
#[tokio::test]
async fn srv_011_a_final_save_refused_outright_is_not_retried() {
    let _timed = Timed::start("srv_011_permanent");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let world = World::start_on_file(
        Content::new(),
        |config| {
            config.worlds[0].save_retry.initial = Duration::from_millis(30);
            // Far past the watchdog: a retried save would hold the return until it ran out.
            config.worlds[0].save_retry.budget = Duration::from_secs(3_600);
        },
        &db,
    )
    .await;
    let id = world.player(Seed::new("Refused")).await;
    let (mut bot, _, _) = world.join("Refused", id).await;
    let refuse = rusqlite::Connection::open(&db).unwrap();
    refuse
        .execute_batch(
            "CREATE TRIGGER refuse_save BEFORE UPDATE ON characters \
             BEGIN SELECT RAISE(ABORT, 'test save refused'); END",
        )
        .unwrap();
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    until(&mut bot, |message| {
        matches!(message, ServerMessage::CharacterList(_))
    })
    .await;
    refuse.execute_batch("DROP TRIGGER refuse_save").unwrap();
    let entered = bot.select_character(id.0).await.unwrap();
    bot.zone_ready(entered.zone).await.unwrap();
    world.end().await;
}

/// SRV-011: a final save whose retry budget has run out is given up, and the character's last
/// state goes to the log with it, so that nothing of it is lost unseen; the return then
/// completes. With a zero budget the first attempt is already past it.
#[tokio::test]
async fn srv_011_a_final_save_past_its_budget_logs_the_last_state() {
    let _timed = Timed::start("srv_011_budget_log");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::srv_011_a_final_save_past_its_budget_logs_the_last_state"
    )) {
        return;
    }
    use tracing::instrument::WithSubscriber as _;
    let audit = super::gm_commands::Audit::default();
    let release = Content::new().build();
    let config = World::config(&release, |config| {
        config.worlds[0].save_retry.budget = Duration::ZERO;
    });
    let harness = Harness::start(config)
        .with_subscriber(audit.subscriber("cs_server::world::session"))
        .await
        .unwrap();
    let world = World {
        harness,
        _release: release,
    };
    let id = world.player(Seed::new("Spent")).await;
    let (mut bot, _, _) = world.join("Spent", id).await;
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    until(&mut bot, |message| {
        matches!(message, ServerMessage::CharacterList(_))
    })
    .await;
    let lines = audit.lines("departure save budget expired");
    assert_eq!(lines.len(), 1, "{}", audit.text());
    assert!(lines[0].contains(&format!("character={id}")), "{}", lines[0]);
    assert!(lines[0].contains("last_state="), "{}", lines[0]);
    world.end().await;
}

/// SRV-011, on a database file: a final save that storage turns away because its retry backlog
/// is full (`queue_full`) is retried as a busy write is. With storage busy and room for one
/// write waiting to be retried, one character's return fills the backlog; another's return
/// then waits for storage too, answering a deletion `not_allowed`, and its `CharacterList`
/// comes only once storage is free.
#[tokio::test]
async fn srv_011_a_final_save_turned_away_by_a_full_storage_queue_is_retried() {
    let _timed = Timed::start("srv_011_queue_full");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let world = World::start_on_file(
        Content::new(),
        |config| {
            config.worlds[0].save_retry.initial = Duration::from_millis(30);
            config.storage.busy_timeout = Duration::from_millis(30);
            config.storage.task.max_pending_retries = 1;
            // The storage task keeps the first return's write until storage is free.
            config.storage.task.max_write_retries = u32::MAX;
            config.storage.task.initial_retry_backoff = Duration::from_millis(10);
            config.storage.task.max_retry_backoff = Duration::from_millis(20);
        },
        &db,
    )
    .await;
    let holder = world.player(Seed::new("Holder")).await;
    let waiter = world.player(Seed::new("Waiter")).await;
    let (mut holder_bot, _, _) = world.join("Holder", holder).await;
    let (mut bot, _, _) = world.join("Waiter", waiter).await;

    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    holder_bot
        .send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    timeout(WATCHDOG, async {
        while world.storage().pending_retries_len() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the first return's write never waited for a retry");

    let stale = world.server().stale_world_requests();
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    bot.send(ClientMessage::MoveInput(MoveInput {
        seq: 1,
        tick: u32::MAX,
        position: [6.0, 0.0, 4.2],
        heading: 0.0,
        mode: MoveMode::Walk,
        speed: None,
    }))
    .unwrap();
    timeout(WATCHDOG, async {
        while world.server().stale_world_requests() == stale {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the move behind the return was not counted");
    bot.send(ClientMessage::DeleteCharacter(DeleteCharacter {
        id: waiter.0,
        confirm_name: "Waiter".into(),
    }))
    .unwrap();
    let seen = until(&mut bot, |message| {
        matches!(message, ServerMessage::DeleteCharacterResult(_))
    })
    .await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::CharacterList(_))),
        "the return completed while storage was busy: {seen:?}"
    );
    match seen.last() {
        Some(ServerMessage::DeleteCharacterResult(result)) => {
            assert_eq!(result.result, DeleteCharacterReason::NotAllowed);
        }
        other => panic!("{other:?}"),
    }

    busy.execute_batch("ROLLBACK").unwrap();
    for bot in [&mut holder_bot, &mut bot] {
        until(bot, |message| matches!(message, ServerMessage::CharacterList(_))).await;
    }
    let entered = bot.select_character(waiter.0).await.unwrap();
    bot.zone_ready(entered.zone).await.unwrap();
    world.end().await;
}

/// NQS-046, ISV-018: an instance that expires after the selection and before `ZoneReady` leaves
/// at entry; a `ready` step that needed it becomes `active`, and that is saved before the
/// character enters the zone.
#[tokio::test]
async fn nqs_046_an_entry_that_expires_a_need_saves_the_step_active() {
    let _timed = Timed::start("nqs_046_entry");
    let world = World::start(needs_content()).await;
    let now = world.storage_now();
    world.server().set_item_expiry_time_for_test(now);
    let quests = BTreeMap::from([(71, stored(QuestStatus::Ready, 1, 0, None))]);
    let id = seed_player(&world, "Lapsing", 1, quests).await;
    let mut state = world.saved(id).await;
    let mut slot = instance(1, 0, 91, 501, 1);
    slot.item.expires = Some(u64::try_from(now + 5).unwrap());
    state.inventory = vec![slot].into();
    world
        .storage()
        .save_character_state(id, state)
        .unwrap()
        .await
        .unwrap();

    let (mut bot, _) = world.world_session("Lapsing").await;
    let entered = bot.select_character(id.0).await.unwrap();
    assert_eq!(
        world.saved(id).await.events.quests[&71].status,
        QuestStatus::Ready
    );
    world.server().set_item_expiry_time_for_test(now + 10);
    let entry = bot.zone_ready(entered.zone).await.unwrap();
    assert!(entry.inventory.unwrap().slots.is_empty());
    let saved = world.saved(id).await;
    assert!(saved.inventory.is_empty());
    assert_eq!(saved.events.quests[&71].status, QuestStatus::Active);
    world.end().await;
}

/// SRV-011, ZON-091, on a database file: a character changes zone while storage is busy, so
/// the change's own save cannot complete, and disconnects while it loads the new zone. The
/// save is finished at the disconnect: storage is freed only once a friend has seen the
/// character go offline, and the character is then saved in the zone it was loading; its account
/// is released only once that save is done.
#[tokio::test]
async fn srv_011_a_disconnect_while_loading_finishes_the_zone_changes_save() {
    let _timed = Timed::start("srv_011_loading_disconnect");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let world = World::start_on_file(
        Content::new().part("social", "[friends]\ninterval=0\n"),
        |config| {
            config.worlds[0].save_retry.initial = Duration::from_millis(30);
            config.storage.busy_timeout = Duration::from_millis(30);
            // A busy write fails back to the session at once, which retries it (SRV-011).
            config.storage.task.max_write_retries = 0;
        },
        &db,
    )
    .await;
    let account = world.account("Mover", GmLevel::GameMaster).await;
    let id = world.character(account, Seed::new("Mover")).await;
    let friend = world.player(Seed::new("Friend")).await;
    let (mut bot, _, _) = world.join("Mover", id).await;
    let (mut watcher, _, _) = world.join("Friend", friend).await;
    watcher.friend_add(FriendAdd { name: "Mover".into() }).unwrap();
    let online = friend_status(&mut watcher).await;
    assert!(online.online, "{online:?}");
    assert_eq!(world.saved(id).await.zone, 1);

    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    bot.gm_command("zone 2").unwrap();
    until(
        &mut bot,
        |message| matches!(message, ServerMessage::ZoneChange(change) if change.zone == 2),
    )
    .await;
    drop(bot);
    let offline = friend_status(&mut watcher).await;
    assert!(!offline.online, "{offline:?}");
    busy.execute_batch("ROLLBACK").unwrap();

    let mut bot = world.relogged("Mover").await;
    assert_eq!(world.saved(id).await.zone, 2);
    let entered = bot.select_character(id.0).await.unwrap();
    assert_eq!(entered.zone, 2);
    bot.zone_ready(2).await.unwrap();
    world.end().await;
}

/// The next `FriendStatus` about "Mover".
async fn friend_status(bot: &mut cs_bot::Bot) -> FriendStatus {
    let seen = until(
        bot,
        |message| matches!(message, ServerMessage::FriendStatus(status) if status.name == "Mover"),
    )
    .await;
    match seen.last() {
        Some(ServerMessage::FriendStatus(status)) => status.clone(),
        other => panic!("{other:?}"),
    }
}

/// SES-015, SRV-011: a return to character selection in combat counts down `combat_delay`, and
/// the periodic saves that fall due meanwhile are only saves: the character is still in the
/// world after one, and no `CharacterList` comes before the countdown ends.
#[tokio::test]
async fn ses_015_a_periodic_save_during_the_logout_countdown_does_not_end_it() {
    let _timed = Timed::start("ses_015_countdown_save");
    let world = World::start_with(Content::new().part("logout", "combat_delay = 3600"), |config| {
        config.worlds[0].save_interval = Duration::from_millis(20);
    })
    .await;
    let id = world.player(Seed::new("Fighter")).await;
    let (mut bot, _, _) = world.join("Fighter", id).await;
    assert!(
        world
            .server()
            .set_character_combat(super::WORLD, 1, id, true)
            .await
    );
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    let seen = until(&mut bot, |message| {
        matches!(message, ServerMessage::LogoutCountdown(_))
    })
    .await;
    match seen.last() {
        Some(ServerMessage::LogoutCountdown(countdown)) => assert_eq!(countdown.seconds, 3600),
        other => panic!("{other:?}"),
    }

    // A marker only a save after this point overwrites.
    let mut marked = world.saved(id).await;
    marked.hp = 1;
    world
        .storage()
        .save_character_state(id, marked)
        .unwrap()
        .await
        .unwrap();
    timeout(WATCHDOG, async {
        while world.saved(id).await.hp == 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no periodic save during the countdown");
    let seen = super::session_barrier(&mut bot).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::CharacterList(_))),
        "the countdown ended at a periodic save: {seen:?}"
    );
    world.end().await;
}

/// SRV-011, on a database file: a periodic save that storage refuses outright is not retried
/// on the save backoff; it is logged as failed, and the next periodic save comes after
/// `save_interval` as usual.
#[tokio::test]
async fn srv_011_a_periodic_save_refused_outright_waits_for_the_next_interval() {
    let _timed = Timed::start("srv_011_periodic_refused");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::srv_011_a_periodic_save_refused_outright_waits_for_the_next_interval"
    )) {
        return;
    }
    use tracing::instrument::WithSubscriber as _;
    let audit = super::gm_commands::Audit::default();
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let release = Content::new().build();
    let config = World::config(&release, |config| {
        config.worlds[0].save_interval = Duration::from_millis(20);
        // A retry on the backoff would come only after the watchdog.
        config.worlds[0].save_retry.initial = Duration::from_secs(3600);
        config.worlds[0].save_retry.max = Duration::from_secs(3600);
    });
    let harness = Harness::start_on_file(config, &db)
        .with_subscriber(audit.subscriber("cs_server::world::session"))
        .await
        .unwrap();
    let world = World {
        harness,
        _release: release,
    };
    let id = world.player(Seed::new("Steady")).await;
    let (_bot, _, _) = world.join("Steady", id).await;

    let refuse = rusqlite::Connection::open(&db).unwrap();
    refuse
        .execute_batch(
            "CREATE TRIGGER refuse_save BEFORE UPDATE ON characters \
             BEGIN SELECT RAISE(ABORT, 'test save refused'); END",
        )
        .unwrap();
    timeout(WATCHDOG, async {
        while audit.lines("periodic character save failed").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no refused periodic save was logged:\n{}", audit.text()));
    assert!(
        audit.lines("retrying periodic character save").is_empty(),
        "{}",
        audit.text()
    );
    refuse.execute_batch("DROP TRIGGER refuse_save").unwrap();

    // A marker only a later periodic save overwrites.
    let mut marked = world.saved(id).await;
    marked.hp = 1;
    world
        .storage()
        .save_character_state(id, marked)
        .unwrap()
        .await
        .unwrap();
    timeout(WATCHDOG, async {
        while world.saved(id).await.hp == 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no periodic save after the refused one");
    world.end().await;
}

/// SRV-011, on a database file: a periodic save that finds storage busy is retried on the save
/// backoff, logged as a retry and not as a failure.
#[tokio::test]
async fn srv_011_a_periodic_save_on_busy_storage_is_retried() {
    let _timed = Timed::start("srv_011_periodic_busy");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::srv_011_a_periodic_save_on_busy_storage_is_retried"
    )) {
        return;
    }
    use tracing::instrument::WithSubscriber as _;
    let audit = super::gm_commands::Audit::default();
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let release = Content::new().build();
    let config = World::config(&release, |config| {
        config.worlds[0].save_interval = Duration::from_millis(20);
        config.worlds[0].save_retry.initial = Duration::from_millis(30);
        config.storage.busy_timeout = Duration::from_millis(30);
        // A busy write fails back to the session at once.
        config.storage.task.max_write_retries = 0;
    });
    let harness = Harness::start_on_file(config, &db)
        .with_subscriber(audit.subscriber("cs_server::world::session"))
        .await
        .unwrap();
    let world = World {
        harness,
        _release: release,
    };
    let id = world.player(Seed::new("Patient")).await;
    let (_bot, _, _) = world.join("Patient", id).await;

    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    timeout(WATCHDOG, async {
        while audit.lines("retrying periodic character save").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no periodic save retry was logged:\n{}", audit.text()));
    busy.execute_batch("ROLLBACK").unwrap();
    let lines = audit.lines("retrying periodic character save");
    assert!(lines[0].contains(&format!("character={id}")), "{}", lines[0]);
    assert!(
        audit.lines("periodic character save failed").is_empty(),
        "{}",
        audit.text()
    );
    world.end().await;
}

/// MSG-001 (`Inventory`): an `InventoryRequest` is answered at most once per 5 s per
/// connection; a second one right after the first is ignored. The zone answers its requests in
/// order, so an unknown bundle's `LootClosed` comes after any snapshot sent before it.
#[tokio::test]
async fn msg_001_a_second_inventory_request_within_five_seconds_is_ignored() {
    let _timed = Timed::start("msg_001_inventory_request");
    let world = World::start(Content::new()).await;
    let id = world.player(Seed::new("Asker")).await;
    let (mut bot, _, _) = world.join("Asker", id).await;
    for _ in 0..2 {
        bot.send(ClientMessage::InventoryRequest(InventoryRequest {}))
            .unwrap();
    }
    bot.send(ClientMessage::LootOpen(LootOpen { bundle: u32::MAX }))
        .unwrap();
    let seen = until(&mut bot, |message| {
        matches!(message, ServerMessage::LootClosed(_))
    })
    .await;
    let snapshots = seen
        .iter()
        .filter(|message| matches!(message, ServerMessage::Inventory(_)))
        .count();
    assert_eq!(snapshots, 1, "{seen:?}");
    world.end().await;
}

/// WAR-011: while a war is open, a player who changes zone out of its timer's zones is sent the
/// timer's slot with kind 0 after `ZoneChange`, as one entering them is sent the time left.
#[tokio::test]
async fn war_011_a_zone_change_out_of_the_timer_zones_clears_the_timer() {
    let _timed = Timed::start("war_011_leave_timer_zones");
    let wars = "[[war]]\nid = 7\nname = \"war.example\"\nkind = \"event\"\nzones = [2]\nnations = [1]\n\
                max_minutes = 5\ntimer = { kind = 1, slot = 3, zones = [2] }\n";
    let world = World::start(super::war_life::war_content(wars)).await;
    let id = world.player(super::war_life::admin("Admin")).await;
    let (mut bot, entity, _) = world.join("Admin", id).await;
    let (opened, _) = super::war_life::gm_seen(&mut bot, entity, "war open 7").await;
    assert!(opened.ok, "{opened:?}");

    bot.gm_command("zone 2").unwrap();
    until(
        &mut bot,
        |message| matches!(message, ServerMessage::ZoneChange(change) if change.zone == 2),
    )
    .await;
    bot.zone_ready(2).await.unwrap();
    until(
        &mut bot,
        |message| matches!(message, ServerMessage::Timer(timer) if timer.slot == 3 && timer.kind == 1),
    )
    .await;

    bot.gm_command("zone 1").unwrap();
    let seen = until(
        &mut bot,
        |message| matches!(message, ServerMessage::ZoneChange(change) if change.zone == 1),
    )
    .await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::Timer(timer) if timer.kind == 0)),
        "{seen:?}"
    );
    let timer = super::war_life::next(&mut bot, |message| {
        matches!(message, ServerMessage::Timer(_) | ServerMessage::ZoneEntered(_))
    })
    .await;
    assert!(
        matches!(&timer, ServerMessage::Timer(timer) if timer.slot == 3 && timer.kind == 0 && timer.seconds.is_none()),
        "{timer:?}"
    );
    world.end().await;
}

/// SRV-011, ZON-091 (Q-1684), on a database file: a character changes zone while storage is
/// busy, returns to character selection while it loads the new zone, and disconnects while that
/// departure's save still waits for storage. The disconnect carries on with the departure's save
/// (it keeps retrying after the connection is gone), and once storage is free the character is
/// saved in the zone it was loading.
#[tokio::test]
async fn srv_011_a_disconnect_during_a_departure_from_loading_keeps_its_save() {
    let _timed = Timed::start("srv_011_departure_disconnect");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::srv_011_a_disconnect_during_a_departure_from_loading_keeps_its_save"
    )) {
        return;
    }
    use tracing::instrument::WithSubscriber as _;
    const RETRY: &str = "retrying departure save";
    let audit = super::gm_commands::Audit::default();
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let release = Content::new().build();
    let config = World::config(&release, |config| {
        config.worlds[0].save_retry.initial = Duration::from_millis(30);
        config.storage.busy_timeout = Duration::from_millis(30);
        // A busy write fails back to the session at once, which retries it (SRV-011).
        config.storage.task.max_write_retries = 0;
    });
    let harness = Harness::start_on_file(config, &db)
        .with_subscriber(audit.subscriber("cs_server::world::session"))
        .await
        .unwrap();
    let world = World {
        harness,
        _release: release,
    };
    let account = world.account("Mover", GmLevel::GameMaster).await;
    let id = world.character(account, Seed::new("Mover")).await;
    let (mut bot, _, _) = world.join("Mover", id).await;

    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    bot.gm_command("zone 2").unwrap();
    until(
        &mut bot,
        |message| matches!(message, ServerMessage::ZoneChange(change) if change.zone == 2),
    )
    .await;
    bot.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
        .unwrap();
    let retries = |at_least: usize| {
        let audit = audit.clone();
        async move {
            timeout(WATCHDOG, async {
                while audit.lines(RETRY).len() < at_least {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("fewer than {at_least} save retries:\n{}", audit.text()));
        }
    };
    retries(1).await;
    drop(bot);
    // The session handles the disconnect within one retry; two more show the save goes on.
    let seen = audit.lines(RETRY).len();
    retries(seen + 2).await;
    busy.execute_batch("ROLLBACK").unwrap();

    let mut bot = world.relogged("Mover").await;
    assert_eq!(world.saved(id).await.zone, 2);
    let entered = bot.select_character(id.0).await.unwrap();
    assert_eq!(entered.zone, 2);
    bot.zone_ready(2).await.unwrap();
    world.end().await;
}
