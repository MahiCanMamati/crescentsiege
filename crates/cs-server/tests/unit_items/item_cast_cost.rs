//! SKS-039, ISV-033 (Q-2242): an item cast whose item has `use_consume` 0 pays its skill's
//! `item` cost as any other cast does: checked at the request and again at fire, taken at fire
//! (`InventoryUpdate { reason: skill }`) from the used place first and then in ISV-034's order,
//! so a cast interrupted before it fires keeps the item. An item with `use_consume` above 0 pays
//! that count at acceptance (`reason: use`) and its skill's `item` cost is skipped.

use cs_bot::proto::{InventoryReason, ItemDestroy, ItemUse, SkillCode};

use super::inventory::{AREAS, SLOTS};
use super::*;

/// 3001 an instant potion and 3002 a scroll with a 1 s cast, each its own skill's `item` cost;
/// 3003 pays `use_consume` 1 and its skill also names it; 3004's skill costs reagent 3005; 3006's
/// skill costs 2 of itself.
const ITEMS: &str = "
[[row]]
id = 3001
name = 'items.potion'
stack_max = 10
use_skill = 4001
[[row]]
id = 3002
name = 'items.scroll'
stack_max = 10
use_skill = 4002
[[row]]
id = 3003
name = 'items.continuance'
stack_max = 10
use_skill = 4003
use_consume = 1
[[row]]
id = 3004
name = 'items.tonic'
stack_max = 10
use_skill = 4004
[[row]]
id = 3005
name = 'items.reagent'
stack_max = 10
[[row]]
id = 3006
name = 'items.pair'
stack_max = 10
use_skill = 4005
";

const SKILLS: &str = "
[[row]]
id = 4001
name = 'test.potion'
aim = 'self'
affects = 'self'
item = 3001
item_count = 1
[[row]]
id = 4002
name = 'test.scroll'
aim = 'self'
affects = 'self'
item = 3002
item_count = 1
cast_time = 1.0
[[row]]
id = 4003
name = 'test.continuance'
aim = 'self'
affects = 'self'
item = 3003
item_count = 1
[[row]]
id = 4004
name = 'test.tonic'
aim = 'self'
affects = 'self'
item = 3005
item_count = 1
[[row]]
id = 4005
name = 'test.pair'
aim = 'self'
affects = 'self'
item = 3006
item_count = 2
";

const EFFECTS: &str = "
[[row]]
skill = 4001
order = 0
kind = 'spell'
amount = 1
[[row]]
skill = 4002
order = 0
kind = 'spell'
amount = 1
[[row]]
skill = 4003
order = 0
kind = 'spell'
amount = 1
[[row]]
skill = 4004
order = 0
kind = 'spell'
amount = 1
[[row]]
skill = 4005
order = 0
kind = 'spell'
amount = 1
";

/// The server on this module's tables, and `name` in zone 1 holding `items`.
async fn start(name: &'static str, items: Vec<InventorySlot>, skills: &str) -> (World, Bot, EntityId) {
    let manifest = manifest(&["looks", "items"]);
    let world = World::start(&[
        ("profile/profile.toml", &manifest),
        ("profile/items.toml", "[inventory]\ncapacity = 1\n"),
        ("tables/inventory_areas.toml", AREAS),
        ("tables/equipment_slots.toml", SLOTS),
        ("tables/items.toml", ITEMS),
        ("tables/skills.toml", skills),
        ("tables/skill_effects.toml", EFFECTS),
        ("profile/rules/regen.luau", NO_REGEN),
    ])
    .await;
    let id = world.player(Seed::new(name, items)).await;
    let (bot, entity, _) = world.join(name, id).await;
    (world, bot, entity)
}

fn use_at(bot: &Bot, seq: u16, serial: u64, index: u16) {
    bot.use_item(ItemUse {
        seq,
        at: pos((1, index)),
        serial,
        target: None,
        point: None,
        status: None,
    })
    .unwrap();
}

/// The bag's held places as (index, item, count), from a fresh `Inventory`.
async fn bag(bot: &mut Bot) -> Vec<(u16, u32, u32)> {
    bot.request_inventory().unwrap();
    let inventory = message(bot, |message| match message {
        ServerMessage::Inventory(inventory) => Some(inventory),
        _ => None,
    })
    .await;
    let mut held: Vec<_> = inventory
        .slots
        .iter()
        .filter(|slot| slot.pos.area == 1)
        .map(|slot| (slot.pos.index, slot.inst.item, slot.inst.count))
        .collect();
    held.sort_unstable();
    held
}

/// The (index, count) each change of `update` leaves, 0 for a cleared place.
fn left(update: &InventoryUpdate) -> Vec<(u16, u32)> {
    update
        .changes
        .iter()
        .map(|change| {
            (
                change.pos.index,
                change.inst.as_ref().map_or(0, |inst| inst.count),
            )
        })
        .collect()
}

fn skill_message(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::SkillFire(_)
            | ServerMessage::SkillFailed(_)
            | ServerMessage::SkillCastStart(_)
            | ServerMessage::SkillInterrupted(_)
    )
}

/// SKS-039, ISV-033 (Q-2242): an instant potion (`use_consume` 0, its skill's `item` itself ×1)
/// is used up by one: the take comes at fire as `InventoryUpdate { reason: skill }`, before the
/// `SkillFire`, and the use's `ItemResult` is `ok`, last.
#[tokio::test]
async fn sks_039_isv_033_q_2242_an_instant_potion_pays_its_skill_item_cost() {
    let _timed = Timed::start("q_2242_potion");
    let (world, mut bot, _) = start("Potion", vec![instance(1, 0, 701, 3001, 3)], SKILLS).await;
    use_at(&bot, 1, 701, 0);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert_eq!(changes.inventory.len(), 1, "{:?}", changes.inventory);
    assert_eq!(changes.inventory[0].reason, InventoryReason::Skill);
    assert_eq!(left(&changes.inventory[0]), [(0, 2)]);
    let update = changes
        .all
        .iter()
        .position(|message| matches!(message, ServerMessage::InventoryUpdate(_)))
        .unwrap();
    let fire = changes
        .all
        .iter()
        .position(|message| matches!(message, ServerMessage::SkillFire(fire) if fire.skill == 4001 && fire.item == Some(3001)))
        .unwrap();
    assert!(update < fire, "{:?}", changes.all);
    assert_eq!(bag(&mut bot).await, [(0, 3001, 2)]);
    world.end().await;
}

/// SKS-039 (Q-2242): a scroll with a cast time is taken at fire, not at the request; a cast
/// interrupted before it fires keeps the scroll.
#[tokio::test]
async fn sks_039_q_2242_a_cast_scroll_is_taken_at_fire_and_kept_when_interrupted() {
    let _timed = Timed::start("q_2242_scroll");
    let (world, mut bot, entity) = start("Scroll", vec![instance(1, 0, 702, 3002, 2)], SKILLS).await;
    let hz = u64::from(world.server().config().worlds[0].tick_rate_hz);

    use_at(&bot, 1, 702, 0);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert!(
        changes.inventory.is_empty(),
        "nothing at the request: {:?}",
        changes.inventory
    );
    assert!(
        changes
            .all
            .iter()
            .any(|message| matches!(message, ServerMessage::SkillCastStart(start) if start.skill == 4002)),
        "{:?}",
        changes.all
    );
    world.tick_zone(WORLD, 1, hz / 2).await.unwrap();
    zone_barrier(&mut bot, entity, |message| {
        matches!(
            message,
            ServerMessage::InventoryUpdate(_) | ServerMessage::SkillFire(_)
        )
    })
    .await;
    world.tick_zone(WORLD, 1, hz).await.unwrap();
    let mut updates = Vec::new();
    message(&mut bot, |message| match message {
        ServerMessage::InventoryUpdate(update) => {
            updates.push(update);
            None
        }
        ServerMessage::SkillFire(fire) if fire.skill == 4002 => Some(()),
        ServerMessage::SkillFailed(failed) => panic!("{failed:?}"),
        _ => None,
    })
    .await;
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].reason, InventoryReason::Skill);
    assert_eq!(left(&updates[0]), [(0, 1)]);

    // Interrupted before it fires: nothing is taken.
    use_at(&bot, 2, 702, 0);
    result(&mut bot, 2, ItemCode::Ok).await;
    bot.skill_cancel().unwrap();
    message(&mut bot, |message| match message {
        ServerMessage::SkillInterrupted(interrupted) => Some(interrupted),
        ServerMessage::SkillFire(fire) => panic!("{fire:?}"),
        _ => None,
    })
    .await;
    world.tick_zone(WORLD, 1, 2 * hz).await.unwrap();
    zone_barrier(&mut bot, entity, |message| {
        matches!(
            message,
            ServerMessage::InventoryUpdate(_) | ServerMessage::SkillFire(_)
        )
    })
    .await;
    assert_eq!(bag(&mut bot).await, [(0, 3002, 1)]);
    world.end().await;
}

/// SKS-039, ISV-033 (Q-2242): the last potion of a stack empties its place, and a second use of
/// that place is refused at the request (`stale`, ISV-030). A use whose skill's `item` cost is
/// not held is refused by the skill (`SkillFailed` `no_item`, without `seq`), its `ItemResult`
/// is `ok` and nothing is consumed.
#[tokio::test]
async fn sks_039_isv_033_q_2242_the_last_potion_empties_its_place_and_a_missing_cost_is_no_item() {
    let _timed = Timed::start("q_2242_last");
    let items = vec![instance(1, 0, 703, 3001, 1), instance(1, 1, 704, 3004, 2)];
    let (world, mut bot, entity) = start("Last", items, SKILLS).await;
    use_at(&bot, 1, 703, 0);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert_eq!(changes.inventory.len(), 1, "{:?}", changes.inventory);
    assert_eq!(changes.inventory[0].reason, InventoryReason::Skill);
    assert_eq!(left(&changes.inventory[0]), [(0, 0)]);
    use_at(&bot, 2, 703, 0);
    let refused = result(&mut bot, 2, ItemCode::Stale).await;
    assert!(!refused.all.iter().any(skill_message), "{:?}", refused.all);

    use_at(&bot, 3, 704, 1);
    let changes = result(&mut bot, 3, ItemCode::Ok).await;
    assert!(changes.inventory.is_empty(), "{:?}", changes.inventory);
    let failed = changes
        .all
        .iter()
        .find_map(|message| match message {
            ServerMessage::SkillFailed(failed) => Some(failed.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (failed.skill, failed.code, failed.seq, failed.cast),
        (4004, SkillCode::NoItem, None, None)
    );
    zone_barrier(&mut bot, entity, |message| {
        matches!(message, ServerMessage::InventoryUpdate(_))
    })
    .await;
    assert_eq!(bag(&mut bot).await, [(1, 3004, 2)]);
    world.end().await;
}

/// SKS-039 (Q-2242): an item with `use_consume` 1 whose skill also names it as its `item` cost
/// pays exactly one, at acceptance (`reason: use`); the skill's cost is skipped.
#[tokio::test]
async fn sks_039_q_2242_use_consume_above_zero_pays_once_and_skips_the_skill_cost() {
    let _timed = Timed::start("q_2242_use_consume");
    let (world, mut bot, _) = start("Continuance", vec![instance(1, 0, 705, 3003, 3)], SKILLS).await;
    use_at(&bot, 1, 705, 0);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert_eq!(changes.inventory.len(), 1, "{:?}", changes.inventory);
    assert_eq!(changes.inventory[0].reason, InventoryReason::Use);
    assert_eq!(left(&changes.inventory[0]), [(0, 2)]);
    assert!(
        changes
            .all
            .iter()
            .any(|message| matches!(message, ServerMessage::SkillFire(fire) if fire.skill == 4003)),
        "{:?}",
        changes.all
    );
    assert_eq!(bag(&mut bot).await, [(0, 3003, 2)]);
    world.end().await;
}

/// SKS-039, ISV-034 (Q-2242): with the item in two bag places, the used place (the one the
/// `ItemUse` names, as a hotkey's source place is) pays first, then ISV-034's order: here the
/// second place, then a cost of 2 from a used place holding 1 takes the rest from the first.
#[tokio::test]
async fn sks_039_isv_034_q_2242_the_used_place_pays_first() {
    let _timed = Timed::start("q_2242_used_place");
    // Item 3006's skill costs 2 of it. From place 3 (2 held): both from place 3.
    let items = vec![instance(1, 0, 706, 3006, 3), instance(1, 3, 707, 3006, 2)];
    let (world, mut bot, _) = start("Places", items, SKILLS).await;
    use_at(&bot, 1, 707, 3);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert_eq!(changes.inventory.len(), 1, "{:?}", changes.inventory);
    assert_eq!(left(&changes.inventory[0]), [(3, 0)]);
    assert_eq!(bag(&mut bot).await, [(0, 3006, 3)]);
    world.end().await;

    let items = vec![instance(1, 0, 708, 3006, 3), instance(1, 3, 709, 3006, 1)];
    let (world, mut bot, _) = start("Spill", items, SKILLS).await;
    use_at(&bot, 1, 709, 3);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    assert_eq!(changes.inventory.len(), 1, "{:?}", changes.inventory);
    let mut after = left(&changes.inventory[0]);
    after.sort_unstable();
    assert_eq!(after, [(0, 2), (3, 0)]);
    assert_eq!(bag(&mut bot).await, [(0, 3006, 2)]);
    world.end().await;
}

/// SKS-039 (Q-2242): the cost is checked again at fire. A scroll that leaves the bag during its
/// cast fails the fire with `no_item` (`SkillFailed` with the cast, then `SkillInterrupted`), and
/// nothing else is taken: the other stack in the bag keeps its count.
#[tokio::test]
async fn sks_039_q_2242_a_scroll_gone_before_fire_fails_with_no_item() {
    let _timed = Timed::start("q_2242_gone");
    let items = vec![instance(1, 0, 710, 3002, 1), instance(1, 1, 711, 3001, 4)];
    let (world, mut bot, entity) = start("Gone", items, SKILLS).await;
    let hz = u64::from(world.server().config().worlds[0].tick_rate_hz);
    use_at(&bot, 1, 710, 0);
    let changes = result(&mut bot, 1, ItemCode::Ok).await;
    let cast = changes
        .all
        .iter()
        .find_map(|message| match message {
            ServerMessage::SkillCastStart(start) if start.skill == 4002 => Some(start.cast),
            _ => None,
        })
        .unwrap();
    bot.destroy_item(ItemDestroy {
        seq: 2,
        at: pos((1, 0)),
        serial: 710,
        count: 0,
    })
    .unwrap();
    let destroyed = result(&mut bot, 2, ItemCode::Ok).await;
    assert_eq!(destroyed.inventory[0].reason, InventoryReason::Destroy);
    world.tick_zone(WORLD, 1, 2 * hz).await.unwrap();
    let failed = message(&mut bot, |message| match message {
        ServerMessage::SkillFailed(failed) => Some(failed),
        ServerMessage::SkillFire(fire) => panic!("{fire:?}"),
        ServerMessage::InventoryUpdate(update) => panic!("{update:?}"),
        _ => None,
    })
    .await;
    assert_eq!(
        (failed.skill, failed.code, failed.cast),
        (4002, SkillCode::NoItem, Some(cast))
    );
    message(&mut bot, |message| match message {
        ServerMessage::SkillInterrupted(interrupted) if interrupted.cast == cast => Some(()),
        ServerMessage::InventoryUpdate(update) => panic!("{update:?}"),
        _ => None,
    })
    .await;
    zone_barrier(&mut bot, entity, |message| {
        matches!(message, ServerMessage::InventoryUpdate(_))
    })
    .await;
    assert_eq!(bag(&mut bot).await, [(1, 3001, 4)]);
    world.end().await;
}
