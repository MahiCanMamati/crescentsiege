//! ISV-033: what the rule `use_item` decides for an item use: a name change it opens (CSS-141)
//! starts the cooldown group, and an output that consumes nothing leaves the place as it is.

use cs_bot::proto::ItemCode;

use super::*;

/// ISV-033, CSS-141: an item whose `use_item` output `opens` a character name change starts its
/// cooldown group for `use_cooldown` s like any other use, so a second use at once is `cooldown`.
#[tokio::test]
async fn isv_033_css_141_an_item_that_opens_a_name_change_starts_its_cooldown() {
    let _timed = Timed::start("rename_cooldown");
    let content = social("[names]\nticket_timeout=5\n[mail]\ninterval=0\n")
        .file(
            "profile/rules/rename.luau",
            r#"return {use_item = function(_, item)
                return {code = "ok", consume = 0, opens = "name_change_character"}
            end}"#,
        )
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.rename'\nstack_max=3\nuse_cooldown=0.25",
        );
    let f = Social::launch(content, &[("Alice", 1, 1)], |db, ids| {
        seed_state(db, ids[0], |state| {
            state.inventory = vec![instance(1, 0, 101, 501, 2)].into();
        });
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    ready(&f, &mut a).await;
    let use_ticket = |bot: &Bot, seq: u16| {
        bot.use_item(ItemUse {
            seq,
            at: Pos { area: 1, index: 0 },
            serial: 101,
            target: None,
            point: None,
            status: None,
        })
        .unwrap();
    };
    use_ticket(&a, 1);
    let ticket = opened(&f, &mut a).await;
    assert_eq!(ticket.kind, NameChangeKind::Character);
    use_ticket(&a, 2);
    let reply = f
        .receive(&mut a, |message| match message {
            ServerMessage::ItemResult(reply) if reply.seq == 2 => Some(reply),
            ServerMessage::NameChangeOpen(open) => panic!("a second ticket opened: {open:?}"),
            _ => None,
        })
        .await;
    assert_eq!(reply.code, cs_bot::proto::ItemCode::Cooldown);
    f.world.harness.shutdown().await.unwrap();
}

/// ISV-033: an `ok` output of `use_item` that consumes nothing (no skill, `consume = 0`) answers
/// `ok` and leaves the place's count; one that consumes 1 takes 1 from the place. An item with a
/// `use_cooldown` makes its group busy (`cooldown`) for exactly that time; one without may be used
/// again at once.
#[tokio::test]
async fn isv_033_a_use_that_consumes_nothing_answers_ok_and_keeps_the_place() {
    let _timed = Timed::start("use_consumes_nothing");
    let content = social("[mail]\ninterval=0\n")
        .file(
            "profile/rules/uses.luau",
            r#"return {use_item = function(_, item)
                return {code = "ok", consume = if item.id == 501 then 0 else 1}
            end}"#,
        )
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.charm'\nstack_max=2\n[[row]]\nid=503\nname='test.tonic'\nstack_max=3\nuse_cooldown=0.25",
        );
    let f = Social::launch(content, &[("Alice", 1, 1)], |db, ids| {
        seed_state(db, ids[0], |state| {
            state.inventory = vec![instance(1, 0, 101, 501, 2), instance(1, 1, 102, 503, 3)].into();
        });
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    ready(&f, &mut a).await;
    // At 20 Hz the 0.25 s cooldown ends 5 ticks after the use: busy after 4, ready after 5. The
    // replies are read without ticking the zone, so only the advances below move its clock.
    for (seq, ticks, serial, code, change) in [
        (1, 0, 101, ItemCode::Ok, None),
        (2, 0, 102, ItemCode::Ok, Some(2)),
        (3, 0, 102, ItemCode::Cooldown, None),
        (4, 0, 101, ItemCode::Ok, None),
        (5, 4, 102, ItemCode::Cooldown, None),
        (6, 1, 102, ItemCode::Ok, Some(1)),
    ] {
        if ticks > 0 {
            f.zone(CombatTestCommand::AdvanceTicks(ticks)).await;
        }
        a.use_item(ItemUse {
            seq,
            at: Pos {
                area: 1,
                index: u16::from(serial == 102),
            },
            serial,
            target: None,
            point: None,
            status: None,
        })
        .unwrap();
        let mut changes = Vec::new();
        let reply = message(&mut a, |message| match message {
            ServerMessage::InventoryUpdate(update) => {
                changes.extend(update.changes);
                None
            }
            ServerMessage::ItemResult(reply) if reply.seq == seq => Some(reply),
            _ => None,
        })
        .await;
        assert_eq!(reply.code, code, "use {seq} of {serial}");
        let counts: Vec<_> = changes
            .iter()
            .map(|change| (change.pos.index, change.inst.as_ref().map(|inst| inst.count)))
            .collect();
        assert_eq!(
            counts,
            change
                .map(|count| (1, Some(count)))
                .into_iter()
                .collect::<Vec<_>>(),
            "use {seq} of {serial}"
        );
    }
    f.world.harness.shutdown().await.unwrap();
}

#[tokio::test]
async fn isv_110_destroy_and_a_consuming_use_write_their_item_log_rows() {
    let _timed = Timed::start("use_destroy_log");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let content = Content::new()
        .file(
            "profile/rules/uses.luau",
            r#"return {use_item = function(_, item)
                return {code = "ok", consume = if item.id == 501 then 0 else 1}
            end}"#,
        )
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.charm'\nstack_max=3\n[[row]]\nid=503\nname='test.tonic'\nstack_max=3",
        );
    let world = World::start_on_file(content, |_| (), &db).await;
    let keeper = world
        .player(Seed::new("Keeper").items(vec![
            instance(1, 0, 101, 501, 3),
            instance(1, 1, 102, 503, 3),
            instance(1, 2, 103, 503, 2),
        ]))
        .await;
    let rows = || -> Vec<(String, i64, i64)> {
        let sql = rusqlite::Connection::open(&db).unwrap();
        sql.prepare("SELECT kind, item, count FROM item_log WHERE kind IN ('destroy', 'use') ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let (mut bot, _, _) = world.join("Keeper", keeper).await;
    for (seq, index, serial) in [(1, 0, 101), (2, 1, 102)] {
        bot.use_item(ItemUse {
            seq,
            at: Pos { area: 1, index },
            serial,
            target: None,
            point: None,
            status: None,
        })
        .unwrap();
        let reply = message(&mut bot, |message| match message {
            ServerMessage::ItemResult(reply) if reply.seq == seq => Some(reply),
            _ => None,
        })
        .await;
        assert_eq!(reply.code, cs_bot::proto::ItemCode::Ok, "{serial}");
    }
    bot.destroy_item(cs_bot::proto::ItemDestroy {
        seq: 3,
        at: Pos { area: 1, index: 2 },
        serial: 103,
        count: 1,
    })
    .unwrap();
    let reply = message(&mut bot, |message| match message {
        ServerMessage::ItemResult(reply) if reply.seq == 3 => Some(reply),
        _ => None,
    })
    .await;
    assert_eq!(reply.code, cs_bot::proto::ItemCode::Ok);
    // Read behind every write queued before it.
    world.saved(keeper).await;
    assert_eq!(
        rows(),
        [("use".to_owned(), 503, 1), ("destroy".to_owned(), 503, 1)]
    );
    world.end().await;
}

/// ISV-030 step 4: a use of a locked place (here locked as a pending service stages it) is `busy`
/// even when the use would leave the place as it is; unlocked, the same use answers `ok`.
#[tokio::test]
async fn isv_030_a_use_of_a_locked_place_is_busy_even_when_it_changes_nothing() {
    let _timed = Timed::start("use_locked_place");
    let content = social("[mail]\ninterval=0\n")
        .file(
            "profile/rules/uses.luau",
            r#"return {use_item = function(_, item) return {code = "ok", consume = 0} end}"#,
        )
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.charm'\nstack_max=2",
        );
    let f = Social::launch(content, &[("Alice", 1, 1)], |db, ids| {
        seed_state(db, ids[0], |state| {
            state.inventory = vec![instance(1, 0, 101, 501, 2)].into();
        });
    })
    .await;
    let (mut a, entered) = f.enter(0).await;
    ready(&f, &mut a).await;
    let lock = |locked| CombatTestCommand::ItemRestrictions {
        entity: entered.entity,
        locked,
    };
    for (seq, locked, code) in [
        (
            1,
            Some(cs_storage::ItemPlace { area: 1, index: 0 }),
            cs_bot::proto::ItemCode::Busy,
        ),
        (2, None, cs_bot::proto::ItemCode::Ok),
    ] {
        f.zone(lock(locked)).await;
        a.use_item(ItemUse {
            seq,
            at: Pos { area: 1, index: 0 },
            serial: 101,
            target: None,
            point: None,
            status: None,
        })
        .unwrap();
        let reply = f
            .receive(&mut a, |message| match message {
                ServerMessage::ItemResult(reply) if reply.seq == seq => Some(reply),
                _ => None,
            })
            .await;
        assert_eq!(reply.code, code, "use {seq}");
    }
    f.world.harness.shutdown().await.unwrap();
}
