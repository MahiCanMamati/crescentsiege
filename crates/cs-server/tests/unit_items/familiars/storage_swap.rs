//! ISV-019, ISV-031 step 5 and 6, FMS-011: a move out of storage whose destination holds a familiar
//! item with filled places would swap that item into storage.

use super::*;

/// ISV-019, FMS-011: a move out of storage onto a bag place holding a familiar item whose places
/// hold an item is a swap that would store that item: `not_allowed` with `familiars.not_empty`,
/// and nothing moves. The same move onto an empty bag place is allowed.
#[tokio::test]
async fn isv_019_fms_011_a_swap_out_of_storage_never_stores_a_filled_familiar_item() {
    let _timed = Timed::start("familiar_storage_swap");
    let world = familiar_shop_world().await;
    const FULL: u64 = 911;
    const EMPTY: u64 = 912;
    let account = world.account("Keeper", GmLevel::Player).await;
    let id = world
        .character(
            account,
            Seed::new(
                "Keeper",
                vec![instance(1, 0, FULL, 600, 1), instance(1, 1, EMPTY, 600, 1)],
            ),
        )
        .await;
    for (serial, name, places) in [
        (FULL, "Full", vec![instance(5, 0, 913, 604, 2)]),
        (EMPTY, "Empty", Vec::new()),
    ] {
        world
            .storage()
            .write_familiar(FamiliarWrite {
                record: record(serial, name, id, !places.is_empty()),
                unique_name: true,
                places: Some(places),
            })
            .unwrap()
            .await
            .unwrap();
    }
    let (mut bot, entity, _) = world.join("Keeper", id).await;
    world.storage_barrier().await;
    let owner = StorageOwner::Account(WORLD, account);
    assert_eq!(
        world
            .server()
            .install_storage_for_test(WORLD, 1, id, entity, owner, 2)
            .await,
        ItemCode::Ok
    );
    move_item(&bot, 1, EMPTY, (1, 1), (2, 0), 0);
    result(&mut bot, 1, ItemCode::Ok).await;
    // Out of storage onto the filled familiar item: the swap would store it.
    move_item(&bot, 2, EMPTY, (2, 0), (1, 0), 0);
    let (changes, detail) = result_detail(&mut bot, 2, ItemCode::NotAllowed).await;
    assert_eq!(detail.as_deref(), Some("familiars.not_empty"));
    assert!(changes.inventory.is_empty(), "nothing moves");
    // Onto an empty bag place it moves.
    move_item(&bot, 3, EMPTY, (2, 0), (1, 2), 0);
    result(&mut bot, 3, ItemCode::Ok).await;
    world.end().await;
}
