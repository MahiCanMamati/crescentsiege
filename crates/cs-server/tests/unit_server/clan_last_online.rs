//! CSS-012/CSS-037 on the running server (TST-007): a member's last online, level and class
//! follow the character's own entering and leaving.
use super::clans::{Social, seed_clan_with, to_character_select};
use super::*;

/// CSS-012, CSS-037: entering the world stores the member's last online; once it has left, the
/// member list shows it offline with the level and class of its saved character, not the ones
/// its clan record held before.
#[tokio::test]
async fn css_037_left_member_shows_its_character_level_and_class_and_stores_last_online() {
    let _timed = Timed::start("css_037_last_online");
    let f = Social::launch(
        Content::new().part("social", ""),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan_with(db, ids, "Blue", |_, members| {
                members[1].level = 9;
                members[1].class = 2;
            });
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (_, members) = f.stored().await;
    let stored = members
        .iter()
        .find(|member| member.character == f.ids[1])
        .unwrap();
    assert!(stored.last_online > 1, "{stored:?}");

    to_character_select(&f, &mut b).await;
    // Duty order: the chief (Alice, online), then Bobby.
    let list = f.members(&mut a).await;
    assert_eq!(list.members.len(), 2, "{list:?}");
    let bobby = &list.members[1];
    assert!(!bobby.online, "{list:?}");
    assert_eq!((bobby.level, bobby.class), (3, 1), "{bobby:?}");
    f.world.harness.shutdown().await.unwrap();
}
