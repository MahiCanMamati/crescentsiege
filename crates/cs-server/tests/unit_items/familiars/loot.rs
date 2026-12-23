//! specs/4C §9: the loot filter, picking a bundle and taking from it. Ports of the socket tests in
//! `tests/zone/familiars/loot.rs`.

use cs_bot::Bot;
use cs_bot::proto::*;
use cs_server::server::CombatTestCommand as Command;
use cs_storage::{CharacterState, GmLevel};

use super::super::{Timed, World, instance, manifest, message};
use super::kit::*;

const DROPS: &str = "
[[row]]
table=1
index=0
kind='item'
value=608
chance=1000000
[[row]]
table=1
index=1
kind='item'
value=609
chance=1000000
[[row]]
table=1
index=2
kind='item'
value=610
chance=1000000
[[row]]
table=1
index=3
kind='item'
value=611
chance=1000000
";

/// The companion content with a monster (template 2) that drops 7 money, a stackable (608), a
/// valuable (609), a cheap (610) and a heavy (611) item; a bag of `bag_size` places; a weight
/// capacity of 10; and a familiar that looks within 7 m of itself and 8 m of its owner every 10 s,
/// consuming one supply per bundle.
async fn loot_world(bag_size: u16) -> World {
    loot_world_with(bag_size, &[]).await
}

/// [`loot_world`] with the release files `extra` added.
async fn loot_world_with(bag_size: u16, extra: &[(&str, &str)]) -> World {
    let items = format!(
        "{ITEMS}
[[row]]
id=608
name='loot.stackable'
stack_max=10
price=10
[[row]]
id=609
name='loot.valuable'
price=1000
[[row]]
id=610
name='loot.cheap'
price=5
[[row]]
id=611
name='loot.heavy'
price=1000
weight=10000
"
    );
    let combat = COMBAT.replace(
        "id=2\nhp_max=100",
        "id=2\nhp_max=100\ndrop_table=1\nmoney_min=7\nmoney_max=7",
    );
    let areas = AREAS.replace("size=16", &format!("size={bag_size}"));
    let profile = manifest(&["looks", "companions", "companions_world", "items", "quests_party"]);
    let mut files = vec![
        ("profile/profile.toml", profile.as_str()),
        (
            "profile/items.toml",
            "[inventory]\ncapacity=10\n[ground]\nopen_range=100",
        ),
        (
            "profile/world/companions.toml",
            "[familiars]\nloot_range=7\nowner_range=8\nloot_consumes=1\nloot_interval=10",
        ),
        (
            "profile/world/quests_party.toml",
            "[party]\nloot_modes=['round_robin']",
        ),
        (
            "profile/rules/loot_test.luau",
            "return { hit_chance=function() return 'normal' end, damage=function() return {hp=10,mp=0,attacker_hp=0,attacker_mp=0,stun=0} end, party_level_ok=function() return true end }",
        ),
        ("tables/items.toml", items.as_str()),
        ("tables/inventory_areas.toml", areas.as_str()),
        ("tables/npc_templates.toml", NPCS),
        ("tables/npc_combat.toml", combat.as_str()),
        ("tables/drop_tables.toml", "[[row]]\nid=1"),
        ("tables/drop_entries.toml", DROPS),
    ];
    files.extend_from_slice(extra);
    start(&files).await
}

/// Kill a fresh monster at `at` credited to `owner`; the bundle `bot` is told of.
async fn leave_drop(world: &World, bot: &mut Bot, owner: EntityId, at: [f32; 3]) -> EntityId {
    let enemy = spawn(world, 2, at).await;
    run(
        world,
        Command::RecordNpcDamage {
            npc: enemy,
            striker: owner,
        },
    )
    .await;
    run(world, Command::Kill(enemy)).await;
    message(bot, |message| match message {
        ServerMessage::LootAvailable(bundle) if bundle.corpse == Some(enemy) => Some(bundle.bundle),
        _ => None,
    })
    .await
}

async fn contents(bot: &mut Bot, bundle: EntityId) -> LootContents {
    bot.open_loot(bundle).unwrap();
    message(bot, |message| match message {
        ServerMessage::LootContents(contents) if contents.bundle == bundle => Some(contents),
        ServerMessage::LootClosed(closed) if closed.bundle == bundle => {
            panic!("bundle inaccessible: {closed:?}")
        }
        _ => None,
    })
    .await
}

/// Every message the session sent before a round trip through it, in order.
async fn sent_so_far(bot: &mut Bot) -> Vec<ServerMessage> {
    bot.gm_command("unit-test-barrier").unwrap();
    let mut messages = Vec::new();
    message(bot, |message| {
        if matches!(&message, ServerMessage::GmResult(result) if !result.ok) {
            return Some(());
        }
        messages.push(message);
        None
    })
    .await;
    messages
}

/// The items picked up (`InventoryUpdate { reason: pick_up }`) and the last money they report.
fn picked_up(messages: &[ServerMessage]) -> (Vec<u32>, Option<u64>) {
    let mut items = Vec::new();
    let mut money = None;
    for message in messages {
        if let ServerMessage::InventoryUpdate(update) = message
            && update.reason == InventoryReason::PickUp
        {
            items.extend(
                update
                    .changes
                    .iter()
                    .filter_map(|change| change.inst.as_ref().map(|item| item.item)),
            );
            money = update.money.or(money);
        }
    }
    (items, money)
}

/// FMS-080: the latest `FamiliarLootFilter` applies. FMS-081: in `loot` stance with a supply,
/// the familiar ignores a bundle at exactly `loot_range`, walks to the nearer of two bundles at
/// an equal distance with the lower id, and skips a bundle too far from its owner with
/// `Notice { familiar, familiars.loot_too_far }`. FMS-082: within 2 m it takes the money and the
/// entries the filter wants (the stackable and the valuable, not the cheap one), leaves an entry
/// too heavy to carry, and consumes `loot_consumes` supply from its places; FMS-011: the supply
/// left keeps the familiar item from being destroyed (`familiars.not_empty`).
#[tokio::test]
async fn fms_080_081_082_walk_tie_break_strict_range_money_filter_weight_and_owner_notice() {
    let _timed = Timed::start("fms_080_082");
    let world = loot_world(16).await;
    let hz = 20;
    const SERIAL: u64 = 700;
    let keeper = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(SERIAL, 600), instance(1, 7, 850, 604, 4)]),
    )
    .await;
    record(&world, keeper, SERIAL, 1, "Finder", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    let start_at = npc_position(&world, pet.id).await;
    move_between(&mut bot, 3, (1, 7), (5, 0), 850, ItemCode::Ok).await;
    // A first filter, replaced by the one that counts.
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: false,
        stackable: false,
        min_value: 0,
    })
    .unwrap();
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: true,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    let exact = leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] + 7.0, start_at[1], start_at[2]],
    )
    .await;
    set_stance(&mut bot, 4, pet.id, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz).await;
    assert_eq!(npc_position(&world, pet.id).await, start_at);
    assert_eq!(contents(&mut bot, exact).await.money, 7);

    let first = leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] + 3.0, start_at[1], start_at[2]],
    )
    .await;
    let second = leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] - 3.0, start_at[1], start_at[2]],
    )
    .await;
    assert!(first < second);
    ticks(&world, hz * 10).await;
    let arrived = npc_position(&world, pet.id).await;
    assert!(
        arrived[0] > start_at[0] + 1.0 && arrived[0] <= start_at[0] + 3.0,
        "{arrived:?}"
    );
    let (items, money) = picked_up(&sent_so_far(&mut bot).await);
    assert_eq!(money, Some(7));
    assert!(items.contains(&608) && items.contains(&609), "{items:?}");
    assert!(!items.contains(&610) && !items.contains(&611), "{items:?}");
    let left = contents(&mut bot, first).await;
    assert_eq!(left.money, 0);
    assert_eq!(
        left.entries.iter().map(|entry| entry.item).collect::<Vec<_>>(),
        [610, 611]
    );
    let untouched = contents(&mut bot, second).await;
    assert_eq!((untouched.money, untouched.entries.len()), (7, 4));
    let supplies = places(&world, SERIAL).await;
    assert_eq!((supplies[0].item.serial, supplies[0].item.count), (850, 3));

    ticks(&world, hz * 9 + 1).await;
    // An active trip is kept while a nearby teleport moves its owner outside the owner radius.
    world
        .server()
        .place_character_for_test(keeper, 1, [26.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    ticks(&world, hz * 10).await;
    let notice = message(&mut bot, |message| match message {
        ServerMessage::Notice(notice) if notice.kind == "familiar" => Some(notice),
        _ => None,
    })
    .await;
    assert_eq!(notice.text.as_deref(), Some("familiars.loot_too_far"));
    assert_eq!(contents(&mut bot, exact).await.money, 7);

    // FMS-011: the supply the trip left in the places still marks the familiar item filled.
    bot.destroy_item(ItemDestroy {
        seq: 5,
        at: Pos { area: 0, index: 1 },
        serial: SERIAL,
        count: 0,
    })
    .unwrap();
    let refused = item_result(&mut bot, 5).await;
    assert_eq!(
        (refused.code, refused.detail.map(|detail| detail.text)),
        (ItemCode::NotAllowed, Some("familiars.not_empty".to_owned()))
    );
    world.end().await;
}

/// FMS-082: the familiar takes as its owner would: not from another player's bundle, only the
/// money when its owner's bag is full, and by the party's loot mode (round robin gives the items
/// to the partner, with `LootNotice` naming the owner as taker).
#[tokio::test]
async fn fms_082_loot_respects_private_claim_full_bag_and_party_distribution() {
    let _timed = Timed::start("fms_082");
    let world = loot_world(4).await;
    let hz = 20;
    let keeper = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![
            worn(700, 600),
            instance(1, 0, 851, 604, 4),
            instance(1, 1, 852, 610, 1),
            instance(1, 2, 853, 610, 1),
        ]),
    )
    .await;
    record(&world, keeper, 700, 1, "Finder", |_| ()).await;
    let peer = owner(&world, "Peer", GmLevel::Player, CharacterState::default()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    let (mut peer_bot, peer_entity, _) = world.join("Peer", peer).await;
    let pet = summon(&mut bot, 2, 1).await;
    move_between(&mut bot, 3, (1, 0), (5, 0), 851, ItemCode::Ok).await;
    gm_as(&mut bot, "give 610 2", true).await;
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: true,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    let denied = leave_drop(&world, &mut peer_bot, peer_entity, [9.0, 0.0, 4.0]).await;
    let full = leave_drop(&world, &mut bot, entity, [5.0, 0.0, 4.0]).await;
    set_stance(&mut bot, 4, pet.id, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 2).await;
    assert_eq!(contents(&mut peer_bot, denied).await.money, 7);
    let remainder = contents(&mut bot, full).await;
    assert_eq!((remainder.money, remainder.entries.len()), (0, 4));

    bot.party_invite(PartyInvite { name: "Peer".into() }).unwrap();
    let invite = message(&mut peer_bot, |message| match message {
        ServerMessage::PartyInvited(invite) => Some(invite),
        _ => None,
    })
    .await;
    peer_bot
        .party_answer(PartyAnswer {
            from: invite.from,
            accept: true,
            blocked: false,
        })
        .unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::PartyInfo(info) => Some(info),
        _ => None,
    })
    .await;
    bot.party_loot(PartyLoot {
        mode: PartyLootMode::RoundRobin,
    })
    .unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::PartyInfo(info) if info.loot == PartyLootMode::RoundRobin => Some(info),
        ServerMessage::PartyResult(result) if result.code != PartyCode::Ok => {
            panic!("could not set party loot mode: {result:?}")
        }
        _ => None,
    })
    .await;
    let shared = leave_drop(&world, &mut bot, entity, [6.0, 0.0, 4.0]).await;
    ticks(&world, hz * 10).await;
    let sent = sent_so_far(&mut peer_bot).await;
    let notice = sent
        .iter()
        .find_map(|message| match message {
            ServerMessage::LootNotice(notice) if notice.item == 608 || notice.item == 609 => Some(notice),
            _ => None,
        })
        .expect("no loot notice for the partner");
    assert_eq!(
        (notice.taker.as_str(), notice.receiver.as_str()),
        ("Keeper", "Peer")
    );
    let (items, _) = picked_up(&sent);
    let mut received: Vec<u32> = items
        .into_iter()
        .filter(|item| *item == 608 || *item == 609)
        .collect();
    received.sort_unstable();
    received.dedup();
    assert_eq!(received, [608, 609], "the partner received both wanted entries");
    let remainder = contents(&mut bot, shared).await;
    assert_eq!((remainder.money, remainder.entries.len()), (0, 2));
    world.end().await;
}

/// FMS-082 with FMS-140: a scripted `familiar_loot_wanted(owner, item, count, filter)` decides which
/// entries the familiar takes in place of the filter: answering true only for the cheap entry
/// (one unit, under a filter of stackable and `min_value` 100 that would take the stackable and the
/// valuable ones), the familiar takes the money and that entry and leaves the rest.
#[tokio::test]
async fn fms_082_140_a_the_loot_rule_chooses_the_entries_taken() {
    let _timed = Timed::start("fms_082_140_a");
    let world = loot_world_with(
        16,
        &[(
            "profile/rules/loot_wanted.luau",
            "return { familiar_loot_wanted=function(owner, item, count, filter) \
             return item.id == 610 and count == 1 and filter.min_value == 100 and filter.stackable end }",
        )],
    )
    .await;
    let hz = 20;
    const SERIAL: u64 = 700;
    let keeper = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(SERIAL, 600), instance(1, 7, 850, 604, 4)]),
    )
    .await;
    record(&world, keeper, SERIAL, 1, "Finder", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    let start_at = npc_position(&world, pet.id).await;
    move_between(&mut bot, 3, (1, 7), (5, 0), 850, ItemCode::Ok).await;
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: true,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    let bundle = leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] + 3.0, start_at[1], start_at[2]],
    )
    .await;
    set_stance(&mut bot, 4, pet.id, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 10).await;
    let (items, money) = picked_up(&sent_so_far(&mut bot).await);
    assert_eq!((items, money), (vec![610], Some(7)));
    let left = contents(&mut bot, bundle).await;
    assert_eq!(
        (
            left.money,
            left.entries.iter().map(|entry| entry.item).collect::<Vec<_>>()
        ),
        (0, vec![608, 609, 611])
    );
    world.end().await;
}

/// The loot world's companions settings, keeping the familiar when its owner dies.
const KEPT_AT_DEATH: &str = "[familiars]\nloot_range=7\nowner_range=8\nloot_consumes=1\nloot_interval=10\n\
                             dismiss_on_owner_death=false";

/// A `Keeper` at (12, 0, 12) with a summoned familiar holding four supplies in its places, the
/// filter enabled for stackable and valuable entries, and a bundle 3 m from the familiar.
async fn looter(world: &World) -> (Bot, EntityId, EntityId, [f32; 3], EntityId) {
    looter_at(world, |at| [at[0] + 3.0, at[1], at[2]]).await
}

/// [`looter`] with the bundle at `bundle_at` of the familiar's position.
async fn looter_at(
    world: &World,
    bundle_at: impl FnOnce([f32; 3]) -> [f32; 3],
) -> (Bot, EntityId, EntityId, [f32; 3], EntityId) {
    let keeper = owner(
        world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(700, 600), instance(1, 7, 850, 604, 4)]),
    )
    .await;
    record(world, keeper, 700, 1, "Finder", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    let start_at = npc_position(world, pet.id).await;
    move_between(&mut bot, 3, (1, 7), (5, 0), 850, ItemCode::Ok).await;
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: true,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    let bundle = leave_drop(world, &mut bot, entity, bundle_at(start_at)).await;
    (bot, entity, pet.id, start_at, bundle)
}

/// FMS-081: a familiar in `loot` stance starts no trip while its owner's filter is disabled, nor
/// (FMS-082, taking as the owner would) while its owner trades; once the trade ends it walks to the
/// bundle and takes from it.
#[tokio::test]
async fn fms_081_082_a_no_trip_while_the_filter_is_off_or_the_owner_trades() {
    let _timed = Timed::start("fms_081_082_a");
    let world = loot_world(16).await;
    let hz = 20;
    let peer = owner(&world, "Peer", GmLevel::Player, CharacterState::default()).await;
    let (mut bot, entity, pet, start_at, bundle) = looter(&world).await;
    let (peer_bot, _, _) = world.join("Peer", peer).await;
    world
        .server()
        .place_character_for_test(peer, 1, [12.0, 0.0, 13.0], 0.0)
        .await
        .unwrap();
    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: false,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 2).await;
    assert_eq!(npc_position(&world, pet).await, start_at, "filter disabled");

    bot.familiar_loot_filter(FamiliarLootFilter {
        enabled: true,
        stackable: true,
        min_value: 100,
    })
    .unwrap();
    peer_bot
        .send(ClientMessage::TradeAsk(TradeAsk { target: entity }))
        .unwrap();
    message(&mut bot, |message| {
        matches!(message, ServerMessage::TradeAsked(_)).then_some(())
    })
    .await;
    bot.send(ClientMessage::TradeAnswer(TradeAnswer { accept: true }))
        .unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::TradeState(state) if state.state == TradePhase::Open => Some(()),
        _ => None,
    })
    .await;
    ticks(&world, hz * 2).await;
    assert_eq!(npc_position(&world, pet).await, start_at, "owner trading");

    bot.send(ClientMessage::TradeCancel(TradeCancel {})).unwrap();
    sent_so_far(&mut bot).await;
    ticks(&world, hz * 10).await;
    assert_eq!(contents(&mut bot, bundle).await.money, 0, "trip after the trade");
    drop(peer_bot);
    world.end().await;
}

/// FMS-082: the familiar takes as its owner would, so with the familiar kept at its owner's death
/// (`familiars.dismiss_on_owner_death` false) a dead owner's familiar in `loot` stance starts no
/// trip and takes nothing.
#[tokio::test]
async fn fms_082_a_a_dead_owners_familiar_takes_nothing() {
    let _timed = Timed::start("fms_082_a");
    let world = loot_world_with(16, &[("profile/world/companions.toml", KEPT_AT_DEATH)]).await;
    let hz = 20;
    let (mut bot, entity, pet, start_at, _) = looter(&world).await;
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    run(&world, Command::Kill(entity)).await;
    ticks(&world, hz * 2).await;
    assert_eq!(npc_position(&world, pet).await, start_at);
    let picked = picked_up(&sent_so_far(&mut bot).await);
    assert_eq!(picked, (vec![], None));
    world.end().await;
}

/// FMS-081: a bundle chosen and then abandoned (the filter turned off one tick into the trip) is not
/// chosen again until 20 s after its choice, though the familiar looks every `loot_interval` (5 s
/// here); 20 s after it was chosen it is chosen again and taken.
#[tokio::test]
async fn fms_081_a_an_abandoned_bundle_waits_out_its_twenty_seconds() {
    let _timed = Timed::start("fms_081_a");
    let world = loot_world_with(
        16,
        &[(
            "profile/world/companions.toml",
            "[familiars]\nloot_range=7\nowner_range=8\nloot_consumes=1\nloot_interval=5",
        )],
    )
    .await;
    let hz = 20;
    let (mut bot, _, pet, _, bundle) = looter(&world).await;
    let filter = |enabled| FamiliarLootFilter {
        enabled,
        stackable: true,
        min_value: 100,
    };
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    // Chosen at this tick; abandoned at the next.
    ticks(&world, 1).await;
    bot.familiar_loot_filter(filter(false)).unwrap();
    sent_so_far(&mut bot).await;
    ticks(&world, 1).await;
    bot.familiar_loot_filter(filter(true)).unwrap();
    sent_so_far(&mut bot).await;
    // Looks at 5 s, 10 s and 15 s after the choice: the bundle is still excluded.
    ticks(&world, hz * 15).await;
    assert_eq!(picked_up(&sent_so_far(&mut bot).await), (vec![], None));
    assert_eq!(contents(&mut bot, bundle).await.money, 7);
    // At 20 s it is chosen again.
    ticks(&world, hz * 10).await;
    assert_eq!(contents(&mut bot, bundle).await.money, 0);
    world.end().await;
}

/// FMS-081: a bundle exactly `owner_range` (8 m) from the owner is not chosen (distances strictly
/// below the ranges): the familiar, 6.5 m from it, stays where it is and its owner gets no
/// `familiars.loot_too_far` notice.
#[tokio::test]
async fn fms_081_b_a_bundle_exactly_owner_range_away_is_not_chosen() {
    let _timed = Timed::start("fms_081_b");
    let world = loot_world(16).await;
    let hz = 20;
    let (mut bot, _, pet, _, bundle) = looter_at(&world, |_| [20.0, 0.0, 12.0]).await;
    let near = [13.5, 0.0, 12.0];
    run(&world, Command::MoveNpc(pet, near)).await;
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 5).await;
    assert_eq!(npc_position(&world, pet).await, near);
    let sent = sent_so_far(&mut bot).await;
    assert!(
        !sent
            .iter()
            .any(|message| matches!(message, ServerMessage::Notice(notice) if notice.kind == "familiar")),
        "{sent:#?}"
    );
    assert_eq!(contents(&mut bot, bundle).await.money, 7);
    world.end().await;
}

/// FMS-081 with FMS-031: on a loot trip the familiar walks to its bundle and not back to its owner,
/// even to a bundle beyond `follow_distance` (3 m) of the owner (here 6 m); a trip that a stance
/// change ends one tick in leaves the familiar following its owner again.
#[tokio::test]
async fn fms_031_081_a_a_trip_outweighs_following_until_the_stance_changes() {
    let _timed = Timed::start("fms_031_081_a");
    let world = loot_world(16).await;
    let hz = 20;
    let (mut bot, _, pet, _, bundle) = looter_at(&world, |_| [18.0, 0.0, 12.0]).await;
    run(&world, Command::MoveNpc(pet, [13.0, 0.0, 12.0])).await;
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 10).await;
    assert_eq!(contents(&mut bot, bundle).await.money, 0);
    drop(bot);
    world.end().await;

    let world = loot_world(16).await;
    let (mut bot, _, pet, _, _) = looter_at(&world, |_| [18.0, 0.0, 12.0]).await;
    run(&world, Command::MoveNpc(pet, [13.0, 0.0, 12.0])).await;
    set_stance(&mut bot, 4, pet, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, 1).await;
    set_stance(&mut bot, 5, pet, Stance::Assist, CompanionCode::Ok).await;
    run(&world, Command::MoveNpc(pet, [18.0, 0.0, 12.0])).await;
    ticks(&world, hz * 5).await;
    let at = npc_position(&world, pet).await;
    let from_owner = ((at[0] - 12.0).powi(2) + (at[2] - 12.0).powi(2)).sqrt();
    assert!(from_owner < 4.0, "the familiar stayed at {at:?}");
    world.end().await;
}

/// FMS-082: `familiars.loot_consumes` (2 here) supplies are consumed per bundle taken from, place
/// by place: the last unit of the first place, then one from the second, which keeps the rest.
/// The places here may hold two supply stacks (places 0 and 1 accept them; no `distinct` column).
#[tokio::test]
async fn fms_082_b_the_supply_is_consumed_across_places_until_the_count_is_met() {
    let _timed = Timed::start("fms_082_b");
    let areas = AREAS.replace("distinct='category'\n", "").replace(
        "place_accept=['number = 604', 'number = 605']",
        "place_accept=['number = 604', 'number = 604', 'number = 605']",
    );
    let world = loot_world_with(
        16,
        &[
            (
                "profile/world/companions.toml",
                "[familiars]\nloot_range=7\nowner_range=8\nloot_consumes=2\nloot_interval=10",
            ),
            ("tables/inventory_areas.toml", &areas),
        ],
    )
    .await;
    let hz = 20;
    const SERIAL: u64 = 700;
    let keeper = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![
            worn(SERIAL, 600),
            instance(1, 7, 850, 604, 1),
            instance(1, 8, 851, 604, 4),
        ]),
    )
    .await;
    record(&world, keeper, SERIAL, 1, "Finder", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    let start_at = npc_position(&world, pet.id).await;
    move_between(&mut bot, 3, (1, 7), (5, 0), 850, ItemCode::Ok).await;
    move_between(&mut bot, 4, (1, 8), (5, 1), 851, ItemCode::Ok).await;
    let bundle = leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] + 3.0, start_at[1], start_at[2]],
    )
    .await;
    set_stance(&mut bot, 5, pet.id, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, hz * 10).await;
    assert_eq!(contents(&mut bot, bundle).await.money, 0);
    let left: Vec<_> = places(&world, SERIAL)
        .await
        .iter()
        .map(|slot| (slot.place.index, slot.item.serial, slot.item.count))
        .collect();
    assert_eq!(left, [(1, 851, 3)]);
    world.end().await;
}

/// FMS-081 with WLD-075 and SKS-084: a `fainting` familiar takes no step, also toward a bundle it
/// would loot. Stunned for 2 s (its own `stunned` status) in `loot` stance with a bundle 3 m away,
/// past the 1.5 s `npc.step_time` its next step would wait for, it stays where it is; once it
/// stands again it walks to the bundle.
#[tokio::test]
async fn fms_081_wld_075_a_fainting_familiar_does_not_walk_to_loot() {
    let _timed = Timed::start("fms_081_faint");
    let skills = format!(
        "{SKILLS}\n[[row]]\nid=9\nname='skill.self_daze'\ncaster='familiar'\npage=0\naim='self'\naffects='self'"
    );
    let effects = format!("{EFFECTS}\n[[row]]\nskill=9\norder=0\nkind='status'\nstatus=1\nduration=2");
    let world = loot_world_with(
        16,
        &[
            ("tables/skills.toml", &skills),
            ("tables/skill_effects.toml", &effects),
            (
                "tables/statuses.toml",
                "[[row]]\nid=1\nkey='daze'\nstates=['stunned']",
            ),
        ],
    )
    .await;
    const SERIAL: u64 = 700;
    let keeper = owner(
        &world,
        "Keeper",
        GmLevel::Administrator,
        holding(vec![worn(SERIAL, 600), instance(1, 7, 850, 604, 4)]),
    )
    .await;
    record(&world, keeper, SERIAL, 1, "Finder", |_| ()).await;
    let (mut bot, entity, _) = world.join("Keeper", keeper).await;
    world
        .server()
        .place_character_for_test(keeper, 1, [12.0, 0.0, 12.0], 0.0)
        .await
        .unwrap();
    let pet = summon(&mut bot, 2, 1).await;
    let start_at = npc_position(&world, pet.id).await;
    move_between(&mut bot, 3, (1, 7), (5, 0), 850, ItemCode::Ok).await;
    leave_drop(
        &world,
        &mut bot,
        entity,
        [start_at[0] + 3.0, start_at[1], start_at[2]],
    )
    .await;
    bot.familiar_cast(skill(4, 9)).unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::SkillEffect(effect) if effect.caster == Some(pet.id) => Some(effect),
        ServerMessage::SkillFailed(failure) if failure.seq == Some(4) => panic!("{failure:?}"),
        _ => None,
    })
    .await;
    match run(&world, Command::InspectBrain(pet.id)).await {
        cs_server::server::CombatTestReply::Brain { state, .. } => assert_eq!(state, "fainting"),
        reply => panic!("{reply:?}"),
    }
    set_stance(&mut bot, 5, pet.id, Stance::Loot, CompanionCode::Ok).await;
    ticks(&world, 36).await;
    assert_eq!(npc_position(&world, pet.id).await, start_at);
    ticks(&world, 60).await;
    assert_ne!(npc_position(&world, pet.id).await, start_at);
    world.end().await;
}
