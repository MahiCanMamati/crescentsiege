//! The places a seal request finds locked (IXS-041, ISV-030, ISV-121, IXS-081): a write of the
//! character's items pending from outside its own session, and a place on its stall.

use cs_bot::proto::{SealInfoRequest, SealList, SealMode, StallAdd, StallOpen};
use cs_storage::{ItemHoldings, ItemTransfer};

use super::seals::make_seal;
use super::*;

/// ISV-121, ISV-030, IXS-041, IXS-081: while a write of the character's items is pending (its
/// storage reply held back, started outside the character's own session), a seal listing for
/// a place the write does not touch answers `busy`, and a seal information request is
/// answered without unlocking the character: the write stays pending until its reply.
#[tokio::test]
async fn isv_121_a_seal_request_during_a_pending_item_write_is_busy_and_leaves_it_pending() {
    let _timed = Timed::start("isv_121_seal_locks");
    let mut f = Fixture::new(true, true, false).await;
    let (_, made) = make_seal(&mut f).await;
    let (scroll_at, scroll_serial) = scroll();
    let saved = f
        .world
        .storage()
        .load_character(f.first)
        .unwrap()
        .await
        .unwrap()
        .unwrap()
        .state;
    // The character's own holdings, unchanged: only the pending write matters.
    let plan = ItemTransfer {
        characters: vec![(
            f.first,
            ItemHoldings {
                slots: saved.inventory.to_vec(),
                money: saved.money,
                revision: saved.item_revision,
            },
        )],
        storage: None,
        log: Vec::new(),
        quests: Default::default(),
    };
    let server = f.world.server();
    assert_eq!(
        server.test_item_transfers(WORLD, 1, f.first, Some(true)).await,
        Some((false, false))
    );
    let first = f.first;
    let a = &mut f.a;
    let observe = async {
        timeout(WATCHDOG, async {
            while server.test_item_transfers(WORLD, 1, first, None).await != Some((true, false)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the write did not become pending");
        a.seal_list(SealList {
            seq: 70,
            mode: SealMode::Seal,
            at: scroll_at.clone(),
            serial: scroll_serial,
        })
        .unwrap();
        item_result(a, 70, ItemCode::Busy).await;
        a.seal_info_request(SealInfoRequest {
            seq: 71,
            serial: made,
        })
        .unwrap();
        receive(a, |message| matches!(message, ServerMessage::SealInfo(_))).await;
        item_result(a, 71, ItemCode::Ok).await;
        // The answered information request left the write pending; release its reply.
        assert_eq!(
            server.test_item_transfers(WORLD, 1, first, Some(false)).await,
            Some((true, false))
        );
    };
    // Whatever the write's outcome, it ends and unlocks the character.
    timeout(WATCHDOG, async {
        tokio::join!(server.transfer_items_for_test(WORLD, 1, plan), observe)
    })
    .await
    .expect("the held write did not finish");
    assert_eq!(
        server.test_item_transfers(WORLD, 1, first, None).await,
        Some((false, false))
    );
    // Once the write is done, the same listing answers.
    f.a.seal_list(SealList {
        seq: 72,
        mode: SealMode::Seal,
        at: scroll_at,
        serial: scroll_serial,
    })
    .unwrap();
    receive(&mut f.a, |message| {
        matches!(message, ServerMessage::SealCandidates(_))
    })
    .await;
    item_result(&mut f.a, 72, ItemCode::Ok).await;
    f.end().await;
}

/// ISV-030 step 4, IXS-041: a seal scroll on its owner's stall is locked: a seal listing for its
/// place answers `busy`, with no write pending.
#[tokio::test]
async fn isv_030_a_seal_listing_for_a_place_on_the_stall_is_busy() {
    let _timed = Timed::start("isv_030_seal_stall");
    let mut f = Fixture::new(true, true, false).await;
    let (scroll_at, scroll_serial) = scroll();
    let list = |seq| SealList {
        seq,
        mode: SealMode::Seal,
        at: scroll_at.clone(),
        serial: scroll_serial,
    };
    f.a.seal_list(list(80)).unwrap();
    receive(&mut f.a, |message| {
        matches!(message, ServerMessage::SealCandidates(_))
    })
    .await;
    item_result(&mut f.a, 80, ItemCode::Ok).await;
    f.a.stall_open(StallOpen { seq: 81 }).unwrap();
    item_result(&mut f.a, 81, ItemCode::Ok).await;
    f.a.stall_add(StallAdd {
        seq: 82,
        place: 0,
        at: scroll_at.clone(),
        serial: scroll_serial,
        count: 1,
        price: 10,
    })
    .unwrap();
    item_result(&mut f.a, 82, ItemCode::Ok).await;
    assert_eq!(
        f.world
            .server()
            .test_item_transfers(WORLD, 1, f.first, None)
            .await,
        Some((false, false))
    );
    f.a.seal_list(list(83)).unwrap();
    item_result(&mut f.a, 83, ItemCode::Busy).await;
    f.end().await;
}
