//! Seal checks of IXS-041 to IXS-047 at their edges: the account and world a sealed character
//! must belong to, the minimum level, the nation check only in one-nation mode, and what a sealed
//! character's information lists.

use cs_bot::proto::{SealCharacter, SealInfoRequest, SealList, SealMode, UnsealCharacter};

use super::seals::make_seal;
use super::*;

async fn info(f: &mut Fixture, seq: u16, serial: u64) -> cs_bot::proto::SealInfo {
    f.a.seal_info_request(SealInfoRequest { seq, serial }).unwrap();
    let ServerMessage::SealInfo(info) =
        receive(&mut f.a, |message| matches!(message, ServerMessage::SealInfo(_))).await
    else {
        unreachable!()
    };
    item_result(&mut f.a, seq, ItemCode::Ok).await;
    info
}

async fn finch_state(f: &Fixture) -> CharacterState {
    f.world
        .storage()
        .load_character(f.target)
        .unwrap()
        .await
        .unwrap()
        .unwrap()
        .state
}

async fn save_finch(f: &Fixture, state: CharacterState) {
    f.world
        .storage()
        .save_character_state(f.target, state)
        .unwrap()
        .await
        .unwrap();
}

/// IXS-042: the sealed character is one of the player's account in this world: another
/// account's character of this world, named rightly, is `stale`.
#[tokio::test]
async fn ixs_042_a_character_of_another_account_is_stale() {
    let _timed = Timed::start("ixs_042_account");
    let mut f = Fixture::new(true, true, false).await;
    let (at, serial) = scroll();
    gm_ok(&mut f.a, "money 100").await;
    f.a.seal_character(SealCharacter {
        seq: 90,
        at,
        serial,
        character: f.other.0,
        name: "Falcon".into(),
        code: "secret123".into(),
    })
    .unwrap();
    item_result(&mut f.a, 90, ItemCode::Stale).await;
    f.end().await;
}

/// IXS-044: `char_seal.min_level` (2 here) is the lowest level that may be sealed: Finch at
/// level 2 is selectable.
#[tokio::test]
async fn ixs_044_a_character_at_the_minimum_level_is_selectable() {
    let _timed = Timed::start("ixs_044_min_level");
    let mut f = Fixture::new(true, true, false).await;
    let mut finch = finch_state(&f).await;
    finch.level = 2;
    save_finch(&f, finch).await;
    let (at, serial) = scroll();
    f.a.seal_list(SealList {
        seq: 91,
        mode: SealMode::Seal,
        at,
        serial,
    })
    .unwrap();
    let ServerMessage::SealCandidates(candidates) = receive(&mut f.a, |message| {
        matches!(message, ServerMessage::SealCandidates(_))
    })
    .await
    else {
        unreachable!()
    };
    let selectable: Vec<_> = candidates.slots.iter().map(|slot| slot.selectable).collect();
    assert_eq!(selectable, [false, true, false]);
    item_result(&mut f.a, 91, ItemCode::Ok).await;
    f.end().await;
}

/// IXS-043: the nation check of a release applies in one-nation mode only: with it off, a
/// character of another nation on the account does not refuse the release.
#[tokio::test]
async fn ixs_043_without_one_nation_mode_another_nation_on_the_account_allows_the_release() {
    let _timed = Timed::start("ixs_043_nations");
    let mut f = Fixture::build(Options::new(true, true, false), |db, [first, _, _]| {
        let actor = db.load_character(first).unwrap().unwrap();
        db.create_character(&NewCharacter {
            account_id: actor.account_id.unwrap(),
            name: "Plover".into(),
            world: WORLD,
            slot: 5,
            nation: 2,
            race: actor.race,
            class: actor.class,
            appearance: actor.appearance,
            state: CharacterState {
                inventory: Default::default(),
                ..actor.state
            },
        })
        .unwrap();
    })
    .await;
    let (at, serial) = make_seal(&mut f).await;
    f.a.unseal_character(UnsealCharacter {
        seq: 92,
        at,
        serial,
        slot: 1,
    })
    .unwrap();
    item_result(&mut f.a, 92, ItemCode::Ok).await;
    f.end().await;
}

/// IXS-047: a sealed character's information lists its worn and bag places.
#[tokio::test]
async fn ixs_047_seal_information_lists_the_worn_and_bag_places() {
    let _timed = Timed::start("ixs_047_pages");
    const SLOTS: &str = "
[[row]]
id=3
key='head'
";
    let mut f = Fixture::build(Options::new(true, true, false).equipment_slots(SLOTS), |_, _| {}).await;
    let (_, made) = make_seal(&mut f).await;
    let mut finch = finch_state(&f).await;
    finch.inventory = vec![
        InventorySlot {
            place: ItemPlace { area: 0, index: 3 },
            ..slot(501, (1 << 48) + 7201, 1)
        },
        slot(501, (1 << 48) + 7202, 2),
    ]
    .into();
    save_finch(&f, finch).await;
    let info = info(&mut f, 93, made).await;
    let places: Vec<_> = info
        .places
        .iter()
        .map(|place| (place.pos.area, place.count))
        .collect();
    assert_eq!(places, [(0, 1), (1, 2)]);
    f.end().await;
}
