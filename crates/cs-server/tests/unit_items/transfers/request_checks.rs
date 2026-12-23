//! Item request checks: an `ItemMove` with an end in the storage area while no storage session is
//! open (ISV-030, ISV-031 step 6, MSG-023), and destroying from a place that enables an area
//! (ISV-011, ISV-032).

use super::*;

/// ISV-031 step 6 (ISV-073): a move out of a storage place that exists, into a bag place that exists,
/// needs an open storage session: `wrong_state`. MSG-023, ISV-030 step 1: a storage index at or past
/// the area's size is `stale`, whatever the destination; so is a bag destination past its area.
#[tokio::test]
async fn isv_031_msg_023_a_move_out_of_closed_storage_is_wrong_state_or_stale_out_of_bounds() {
    let _timed = Timed::start("closed_storage_move");
    let values = "[inventory]\nmoney_max=100\n[storage]\nscope='character'\nopen_fee=0";
    let world = transfer_world(values, None, false).await;
    let account = world.account("keeper", GmLevel::Player).await;
    let id = world
        .character(account, Seed::new("Keeper", vec![instance(1, 0, 51, 1001, 1)]))
        .await;
    let (mut bot, _, _) = world.join("keeper", id).await;
    // Storage area 2 has 4 places; bag area 1 has 8.
    move_item(&bot, 1, 61, (2, 0), (1, 5), 0);
    result(&mut bot, 1, ItemCode::WrongState).await;
    move_item(&bot, 2, 61, (2, 3), (1, 7), 0);
    result(&mut bot, 2, ItemCode::WrongState).await;
    move_item(&bot, 3, 61, (2, 4), (1, 5), 0);
    result(&mut bot, 3, ItemCode::Stale).await;
    move_item(&bot, 4, 61, (2, 0), (1, 8), 0);
    result(&mut bot, 4, ItemCode::Stale).await;
    world.end().await;
}

/// ISV-011, ISV-032: an item may not leave a place that enables a non-empty `extra` area, so
/// destroying its whole stack (by count or by the zero sentinel) is `not_allowed`, while
/// destroying a part, which leaves the place enabling, goes ahead.
#[tokio::test]
async fn isv_011_032_an_enabling_stack_is_destroyed_only_in_part() {
    let _timed = Timed::start("destroy_enabling");
    let areas = format!(
        "{AREAS}\n[[row]]\nid = 5\nkey = 'pouch'\nkind = 'extra'\nsize = 2\nenabled_by = {{area = 1, index = 1}}\n"
    );
    let items = format!("{ITEMS}\n[[row]]\nid = 2101\nname = 'items.pouch'\nstack_max = 8\ncapacity = 2\n");
    let world = transfer_world_with("[inventory]\nmoney_max=100", None, false, &areas, &items).await;
    let account = world.account("keeper", GmLevel::Player).await;
    let id = world
        .character(
            account,
            Seed::new(
                "Keeper",
                vec![instance(1, 1, 301, 2101, 3), instance(5, 0, 302, 2001, 1)],
            ),
        )
        .await;
    let (mut bot, _, _) = world.join("keeper", id).await;
    let destroy = |seq, count| cs_bot::proto::ItemDestroy {
        seq,
        at: pos((1, 1)),
        serial: 301,
        count,
    };
    bot.destroy_item(destroy(1, 0)).unwrap();
    result(&mut bot, 1, ItemCode::NotAllowed).await;
    bot.destroy_item(destroy(2, 3)).unwrap();
    result(&mut bot, 2, ItemCode::NotAllowed).await;
    bot.destroy_item(destroy(3, 1)).unwrap();
    result(&mut bot, 3, ItemCode::Ok).await;
    // The 2 left are now the whole stack.
    bot.destroy_item(destroy(4, 2)).unwrap();
    result(&mut bot, 4, ItemCode::NotAllowed).await;
    world.end().await;
}
