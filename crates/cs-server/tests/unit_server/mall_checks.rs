//! MCS-060, MCS-062 and MCS-063 checks of the zone's mall sessions: which balance a window
//! shows and hears, and a GM delivery to storage.

use super::*;

fn mall_balances(seen: &[ServerMessage]) -> Vec<u64> {
    seen.iter()
        .filter_map(|msg| match msg {
            ServerMessage::MallBalance(balance) => Some(balance.balance),
            _ => None,
        })
        .collect()
}

/// MCS-063: `MallBalance` goes to an account whose character has the mall open, after a change:
/// a change while the mall is closed sends none, and the next `MallOpen` shows it; with the mall
/// open, a GM `mallpoints` change sends the new balance.
#[tokio::test]
async fn mcs_063_mall_balance_reaches_only_an_open_mall() {
    let _timed = Timed::start("mcs_063_closed");
    let world = World::start(mall_content(None, MENUS, "[mall]\nbalance_max = 100", OFFERS)).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    set_points(&world, "customer", 14).await;
    let (mut player, entity, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;

    gm(&mut manager, "mallpoints +6 Customer").await;
    let seen = zone_barrier(&mut player, entity).await;
    assert_eq!(mall_balances(&seen), Vec::<u64>::new(), "{seen:?}");
    assert_eq!(open(&mut player, 1).await.balance, 20);

    gm(&mut manager, "mallpoints +1 Customer").await;
    balance_reply(&mut player, 21).await;

    player.mall_close().unwrap();
    zone_barrier(&mut player, entity).await;
    gm(&mut manager, "mallpoints +2 Customer").await;
    let seen = zone_barrier(&mut player, entity).await;
    assert_eq!(mall_balances(&seen), Vec::<u64>::new(), "{seen:?}");
    assert_eq!(open(&mut player, 2).await.balance, 23);
    drop((player, manager));
    world.end().await;
}

/// MCS-060: `MallOpen` shows the account's balance as the storage snapshot has it when that is
/// newer than the one the window last heard: a balance set while the mall was closed, without
/// a notification to the zone, shows at the next opening.
#[tokio::test]
async fn mcs_060_reopening_shows_a_balance_set_while_the_mall_was_closed() {
    let _timed = Timed::start("mcs_060_reopen");
    let world = World::start(mall_content(None, MENUS, "", OFFERS)).await;
    let id = customer(&world, "customer", "Customer", 0, vec![]).await;
    set_points(&world, "customer", 14).await;
    let (mut bot, entity, _) = arrive(&world, "customer", id).await;
    assert_eq!(open(&mut bot, 1).await.balance, 14);
    bot.mall_close().unwrap();
    zone_barrier(&mut bot, entity).await;

    set_points(&world, "customer", 30).await;
    assert_eq!(open(&mut bot, 2).await.balance, 30);
    world.end().await;
}

/// MCS-062 and MCS-063: a GM `mallgive` with `mall.deliver = storage` reads the character's
/// storage, puts the offer's units there and answers the GM, with no session request waiting on
/// it.
#[tokio::test]
async fn mcs_062_a_gm_mall_gift_to_storage_is_delivered_and_answered() {
    let _timed = Timed::start("mcs_062_gm_storage");
    let items = "[inventory]\ncapacity = 9\n[storage]\nscope = 'character'\n";
    let content =
        mall_content(None, MENUS, "[mall]\ndeliver = 'storage'", OFFERS).file("profile/items.toml", items);
    let world = World::start(content).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    let (_player, _, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;

    gm(&mut manager, "mallgive 2 Customer").await;
    let saved = world
        .storage()
        .load_item_storage(cs_storage::StorageOwner::Character(player_id), 2)
        .unwrap()
        .await
        .unwrap();
    let units: Vec<_> = saved
        .slots
        .iter()
        .map(|slot| (slot.item.item, slot.item.count))
        .collect();
    assert_eq!(units, [(2001, 5)]);
    assert!(world.saved(player_id).await.inventory.is_empty());
    drop(manager);
    world.end().await;
}

/// MSG-082 and MCS-060: a mall request that arrives while the character's item transfer (here a
/// GM `mallgive` to the bag, held by the test hook) is pending waits for it, while another
/// character's opening goes ahead: the delivery's `InventoryUpdate` comes first, then the
/// opening, answered `ok`.
#[tokio::test]
async fn msg_082_a_mall_request_waits_for_the_characters_pending_item_transfer() {
    let _timed = Timed::start("msg_082_mall_waits");
    let world = World::start(mall_content(None, MENUS, "", OFFERS)).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    set_points(&world, "customer", 14).await;
    let (mut player, _, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;
    let watcher_id = customer(&world, "watcher", "Watcher", 0, vec![]).await;
    let (mut watcher, _, _) = arrive(&world, "watcher", watcher_id).await;
    let server = world.server();
    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(true)).await,
        Some((false, false))
    );
    manager.gm_command("mallgive 3 Customer").unwrap();
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, player_id, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the gift's write did not become pending");

    player.mall_request(MallRequest { seq: 1 }).unwrap();
    // The player's session now waits on its mall request, and the manager's on its gift. A third
    // session opens its mall twice, after the request: the second opening is answered on a later
    // pass of the zone's mall work than the one that saw the request and the one after it, so the
    // player's opening has had its chances to start (and be answered) ahead of the transfer.
    assert_eq!(open(&mut watcher, 1).await.balance, 0);
    watcher.mall_close().unwrap();
    assert_eq!(open(&mut watcher, 2).await.balance, 0);
    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(false)).await,
        Some((true, false))
    );
    let seen = until(
        &mut player,
        |msg| matches!(msg, ServerMessage::ItemResult(result) if result.seq == 1),
    )
    .await;
    let order: Vec<_> = seen
        .iter()
        .filter_map(|msg| match msg {
            ServerMessage::InventoryUpdate(update) if update.reason == InventoryReason::Mall => {
                Some("delivery".to_owned())
            }
            ServerMessage::MallOpen(open) => Some(format!("open {}", open.balance)),
            ServerMessage::ItemResult(result) => Some(format!("result {:?}", result.code)),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["delivery", "open 14", "result Ok"], "{seen:?}");
    assert!(
        message(&mut manager, |msg| match msg {
            ServerMessage::GmResult(result) => Some(result),
            _ => None,
        })
        .await
        .ok,
        "the gift is answered"
    );
    drop((player, manager));
    world.end().await;
}

/// MCS-061: "balance ≥ price": a balance equal to the offer's price buys it, leaving 0; one
/// point less is refused `not_enough_money` with `items.mall.no_points`. MCS-062: a delivery to
/// the bag is answered `ok` without the storage detail.
#[tokio::test]
async fn mcs_061_a_balance_equal_to_the_price_buys_the_offer() {
    let _timed = Timed::start("mcs_061_exact");
    let world = World::start(mall_content(None, MENUS, "", OFFERS)).await;
    let id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let account = account_id(&world, "customer").await;
    set_points(&world, "customer", 2).await;
    let (mut bot, _, _) = arrive(&world, "customer", id).await;
    assert_eq!(open(&mut bot, 1).await.balance, 2);
    // Offer 2 costs 6 points.
    buy(&bot, 2, 2, 6);
    result_detail(&mut bot, 2, ItemCode::NotEnoughMoney, "items.mall.no_points").await;
    assert_eq!(balance(&world, account).await, 2);

    bot.mall_close().unwrap();
    set_points(&world, "customer", 1).await;
    assert_eq!(open(&mut bot, 3).await.balance, 1);
    // Offer 3 costs 1 point: one unit of item 2005 to the bag.
    buy(&bot, 4, 3, 1);
    let seen = until(
        &mut bot,
        |msg| matches!(msg, ServerMessage::ItemResult(result) if result.seq == 4),
    )
    .await;
    assert_eq!(mall_balances(&seen), [0], "{seen:?}");
    assert!(
        matches!(seen.last(), Some(ServerMessage::ItemResult(result)) if result.code == ItemCode::Ok && result.detail.is_none()),
        "{seen:?}"
    );
    assert_eq!(balance(&world, account).await, 0);
    world.end().await;
}

/// ISV-121 and MCS-062: while a character's item write is pending its places stay locked, so a
/// second GM `mallgive` to it meanwhile is refused at once with `busy`; the first is delivered when
/// its write ends.
#[tokio::test]
async fn isv_121_a_mall_gift_while_the_characters_write_is_pending_is_refused() {
    let _timed = Timed::start("isv_121_mall_busy");
    let world = World::start(mall_content(None, MENUS, "", OFFERS)).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    let second = world.account("second", GmLevel::Administrator).await;
    let second_id = world.character(second, Seed::new("Second")).await;
    let (mut player, entity, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;
    let (mut second, _, _) = arrive(&world, "second", second_id).await;
    let server = world.server();
    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(true)).await,
        Some((false, false))
    );
    manager.gm_command("mallgive 3 Customer").unwrap();
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, player_id, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the gift's write did not become pending");

    let refused = gm_reply(&mut second, "mallgive 3 Customer").await;
    assert!(!refused.ok && refused.text.contains("Busy"), "{refused:?}");

    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(false)).await,
        Some((true, false))
    );
    let delivered = until(
        &mut player,
        |msg| matches!(msg, ServerMessage::InventoryUpdate(update) if update.reason == InventoryReason::Mall),
    )
    .await;
    assert!(!delivered.is_empty());
    let first = message(&mut manager, |msg| match msg {
        ServerMessage::GmResult(result) => Some(result),
        _ => None,
    })
    .await;
    assert!(first.ok, "{first:?}");
    let seen = zone_barrier(&mut player, entity).await;
    let more = seen
        .iter()
        .filter(|msg| matches!(msg, ServerMessage::InventoryUpdate(update) if update.reason == InventoryReason::Mall))
        .count();
    assert_eq!(more, 0, "{seen:?}");
    drop((player, manager, second));
    world.end().await;
}

/// MCS-061 (`item_log` kind `mall`) and ISV-110: a purchase logs one `mall` row per place it
/// adds units to, with the units added; the items already in the bag are not logged.
#[tokio::test]
async fn mcs_061_a_purchase_logs_only_the_delivered_units() {
    let _timed = Timed::start("mcs_061_log");
    let work = tempfile::tempdir().unwrap();
    let db = work.path().join("cs.db");
    let world = World::start_on_file(mall_content(None, MENUS, "", OFFERS), |_| (), &db).await;
    let id = customer(
        &world,
        "customer",
        "Customer",
        0,
        vec![crate::item_extras::slot(2004, 901, 1)],
    )
    .await;
    set_points(&world, "customer", 5).await;
    let (mut bot, _, _) = arrive(&world, "customer", id).await;
    assert_eq!(open(&mut bot, 1).await.balance, 5);
    buy(&bot, 2, 3, 1);
    result(&mut bot, 2, ItemCode::Ok).await;
    let sql = rusqlite::Connection::open(&db).unwrap();
    let logged: Vec<(i64, i64)> = sql
        .prepare("SELECT item, count FROM item_log WHERE kind = 'mall' ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(logged, [(2005, 1)]);
    world.end().await;
}

/// MCS-061 and MCS-063: a GM change committed while a purchase's write is still pending at the
/// zone (replies held by the test hook) is newer than the purchase's balance; when the purchase
/// ends, the open mall keeps showing the newer balance.
#[tokio::test]
async fn mcs_063_a_change_during_a_purchase_write_keeps_the_newer_balance() {
    let _timed = Timed::start("mcs_063_newer");
    let world = World::start(mall_content(None, MENUS, "[mall]\nbalance_max = 100", OFFERS)).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let account = account_id(&world, "customer").await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    set_points(&world, "customer", 5).await;
    let (mut player, _, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;
    assert_eq!(open(&mut player, 1).await.balance, 5);
    let server = world.server();
    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(true)).await,
        Some((false, false))
    );
    buy(&player, 2, 3, 1);
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, player_id, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the purchase's write did not become pending");
    // Storage takes the change after the purchase it already has: 5 - 1 + 10.
    gm(&mut manager, "mallpoints +10 Customer").await;
    balance_reply(&mut player, 14).await;
    assert_eq!(balance(&world, account).await, 14);

    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(false)).await,
        Some((true, false))
    );
    let seen = until(
        &mut player,
        |msg| matches!(msg, ServerMessage::ItemResult(result) if result.seq == 2),
    )
    .await;
    assert!(
        matches!(seen.last(), Some(ServerMessage::ItemResult(result)) if result.code == ItemCode::Ok),
        "{seen:?}"
    );
    assert!(
        mall_balances(&seen).iter().all(|&points| points == 14),
        "{seen:?}"
    );
    drop((player, manager));
    world.end().await;
}

/// ISV-121 and MCS-062 with `mall.deliver = storage`: a second GM `mallgive` while the first
/// gift's write is pending is refused with `busy` once its storage read ends; only the first
/// gift reaches the storage.
#[tokio::test]
async fn isv_121_a_storage_mall_gift_while_a_write_is_pending_is_refused() {
    let _timed = Timed::start("isv_121_storage_busy");
    let items = "[inventory]\ncapacity = 9\n[storage]\nscope = 'character'\n";
    let content =
        mall_content(None, MENUS, "[mall]\ndeliver = 'storage'", OFFERS).file("profile/items.toml", items);
    let world = World::start(content).await;
    let player_id = customer(&world, "customer", "Customer", 0, vec![]).await;
    let manager = world.account("manager", GmLevel::Administrator).await;
    let manager_id = world.character(manager, Seed::new("Manager")).await;
    let second = world.account("second", GmLevel::Administrator).await;
    let second_id = world.character(second, Seed::new("Second")).await;
    let (_player, _, _) = arrive(&world, "customer", player_id).await;
    let (mut manager, _, _) = arrive(&world, "manager", manager_id).await;
    let (mut second, _, _) = arrive(&world, "second", second_id).await;
    let server = world.server();
    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(true)).await,
        Some((false, false))
    );
    manager.gm_command("mallgive 2 Customer").unwrap();
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, player_id, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the gift's write did not become pending");

    let refused = gm_reply(&mut second, "mallgive 2 Customer").await;
    assert!(!refused.ok && refused.text.contains("Busy"), "{refused:?}");

    assert_eq!(
        server.test_item_transfers(WORLD, 1, player_id, Some(false)).await,
        Some((true, false))
    );
    let first = message(&mut manager, |msg| match msg {
        ServerMessage::GmResult(result) => Some(result),
        _ => None,
    })
    .await;
    assert!(first.ok, "{first:?}");
    let saved = world
        .storage()
        .load_item_storage(cs_storage::StorageOwner::Character(player_id), 2)
        .unwrap()
        .await
        .unwrap();
    let units: Vec<_> = saved
        .slots
        .iter()
        .map(|slot| (slot.item.item, slot.item.count))
        .collect();
    assert_eq!(units, [(2001, 5)]);
    drop((manager, second));
    world.end().await;
}
