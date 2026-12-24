//! CSS-176 on the running server (TST-007): what the clan service still holds for a character
//! once it has left, while another character stays online.
use cs_bot::proto::{ClanEventKind, ClanRemove, ServerMessage, SocialAction, SocialCode};

use super::clans::{Social, answer, seed_clan, to_character_select};
use super::*;

/// CSS-176: request intervals are per character; the one that leaves releases its own and the
/// one that stays keeps its own.
#[tokio::test]
async fn css_176_leaving_releases_only_its_own_request_intervals() {
    let _timed = Timed::start("css_176_intervals");
    let f = Social::launch(
        Content::new().part("social", ""),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |_, _| {},
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    for bot in [&mut a, &mut b] {
        bot.clan_points_request().unwrap();
        let points = f
            .receive(bot, |message| match message {
                ServerMessage::ClanPoints(points) => Some(points),
                _ => None,
            })
            .await;
        assert!(!points.ok, "outside a clan");
    }
    let api = f.clans();
    for index in [0, 1] {
        let held = api.retained_for_test(f.ids[index]);
        assert!(held.contains(&"intervals"), "{index}: {held:?}");
    }
    to_character_select(&f, &mut a).await;
    let released = timeout(WATCHDOG, async {
        while !api.retained_for_test(f.ids[0]).is_empty() {
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "still held: {:?}",
        api.retained_for_test(f.ids[0])
    );
    let held = api.retained_for_test(f.ids[1]);
    assert!(held.contains(&"intervals"), "{held:?}");
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-176: a clan invite, an alliance invite and a war challenge are held for the two
/// characters they name and for no one else online, and another character leaving ends none.
#[tokio::test]
async fn css_176_invites_and_challenges_are_held_only_for_the_characters_they_name() {
    use cs_bot::proto::{AllianceInvite, ClanInvite, ClanWarDeclare, ClanWarKind};
    let _timed = Timed::start("css_176_named");
    let f = Social::launch(
        Content::new().part("social", ""),
        &[
            ("Alice", 1, 1),
            ("Bobby", 1, 1),
            ("Carol", 1, 1),
            ("Dana", 1, 1),
            ("Erin", 1, 1),
        ],
        |db, ids| {
            for (index, name) in [(0, "Blue"), (1, "Gold"), (4, "Grey")] {
                seed_clan(db, &ids[index..=index], name);
            }
        },
    )
    .await;
    let (mut a, alice) = f.enter(0).await;
    let (b, _) = f.enter(1).await;
    let (mut c, carol) = f.enter(2).await;
    let (mut d, _) = f.enter(3).await;
    let (mut e, erin) = f.enter(4).await;
    let api = f.clans();
    let held = |index: usize| api.retained_for_test(f.ids[index]);

    a.clan_invite(ClanInvite { target: carol.entity }).unwrap();
    f.receive(&mut c, |message| match message {
        ServerMessage::ClanInvited(invite) => Some(invite),
        _ => None,
    })
    .await;
    assert!(held(0).contains(&"clan invites"), "{:?}", held(0));
    assert!(held(2).contains(&"clan invites"), "{:?}", held(2));
    assert!(held(2).contains(&"invite reservations"), "{:?}", held(2));
    for index in [1, 3, 4] {
        assert!(
            !held(index).contains(&"clan invites"),
            "{index}: {:?}",
            held(index)
        );
    }

    b.alliance_invite(AllianceInvite { target: alice.entity })
        .unwrap();
    f.receive(&mut a, |message| match message {
        ServerMessage::AllianceInvited(invite) => Some(invite),
        _ => None,
    })
    .await;
    for index in [0, 1] {
        assert!(
            held(index).contains(&"alliance invites"),
            "{index}: {:?}",
            held(index)
        );
    }
    for index in [2, 3, 4] {
        assert!(
            !held(index).contains(&"alliance invites"),
            "{index}: {:?}",
            held(index)
        );
    }

    a.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::War,
        target: Some(erin.entity),
        name: None,
    })
    .unwrap();
    f.receive(&mut e, |message| match message {
        ServerMessage::ClanWarChallenged(challenge) => Some(challenge),
        _ => None,
    })
    .await;
    for index in [0, 4] {
        assert!(held(index).contains(&"challenges"), "{index}: {:?}", held(index));
    }
    for index in [1, 2, 3] {
        assert!(!held(index).contains(&"challenges"), "{index}: {:?}", held(index));
    }

    // A character none of them names leaves: every one of them stays.
    to_character_select(&f, &mut d).await;
    let released = timeout(WATCHDOG, async {
        while !held(3).is_empty() {
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(released.is_ok(), "still held: {:?}", held(3));
    assert!(held(2).contains(&"clan invites"), "{:?}", held(2));
    assert!(held(2).contains(&"invite reservations"), "{:?}", held(2));
    assert!(held(0).contains(&"alliance invites"), "{:?}", held(0));
    assert!(held(4).contains(&"challenges"), "{:?}", held(4));
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-045, CSS-176: a pending clan event delivered at entry is acknowledged (storage no longer
/// holds it), after which nothing is held for the character, and nothing once it has left.
#[tokio::test]
async fn css_045_delivered_pending_event_is_acknowledged_and_then_released() {
    let _timed = Timed::start("css_045_acks");
    let f = Social::launch(
        Content::new().part("social", ""),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    a.clan_remove(ClanRemove { name: "Bobby".into() }).unwrap();
    f.result(&mut a, SocialAction::ClanRemove, SocialCode::Ok).await;
    assert_eq!(f.pending(f.ids[1]).await.len(), 1);
    let (mut b, _) = f.enter(1).await;
    f.clan_event(&mut b, ClanEventKind::Removed).await;
    let api = f.clans();
    let acknowledged = timeout(WATCHDOG, async {
        loop {
            let held = api.retained_for_test(f.ids[1]);
            if !held.contains(&"pending acknowledgements") && f.pending(f.ids[1]).await.is_empty() {
                break held;
            }
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        acknowledged.is_ok(),
        "still held: {:?}",
        api.retained_for_test(f.ids[1])
    );
    to_character_select(&f, &mut b).await;
    let released = timeout(WATCHDOG, async {
        while !api.retained_for_test(f.ids[1]).is_empty() {
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        released.is_ok(),
        "still held: {:?}",
        api.retained_for_test(f.ids[1])
    );
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-030, CSS-013: each pending invite holds a place against the clan's member maximum; an
/// invite that ends gives its place back and leaves the others' held.
#[tokio::test]
async fn css_030_pending_invites_hold_places_until_each_ends() {
    use cs_bot::proto::ClanInvite;
    let _timed = Timed::start("css_030_places");
    let f = Social::launch(
        Content::new().part("social", "[clans]\nmember_max=3\n"),
        &[
            ("Alice", 1, 1),
            ("Bobby", 1, 1),
            ("Carol", 1, 1),
            ("Dana", 1, 1),
            ("Erin", 1, 1),
        ],
        |_, _| {},
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, be) = f.enter(1).await;
    let (mut c, ce) = f.enter(2).await;
    let (mut d, de) = f.enter(3).await;
    let (_e, ee) = f.enter(4).await;
    f.create(&mut a, "Blue").await;
    let to_bobby = f.invite(&a, &mut b, be.entity).await;
    f.invite(&a, &mut c, ce.entity).await;
    // One member and two pending invites fill the three places.
    a.clan_invite(ClanInvite { target: de.entity }).unwrap();
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::ClanFull)
        .await;
    answer(&b, to_bobby, false);
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::Declined)
        .await;
    f.invite(&a, &mut d, de.entity).await;
    a.clan_invite(ClanInvite { target: ee.entity }).unwrap();
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::ClanFull)
        .await;
    f.world.harness.shutdown().await.unwrap();
}
