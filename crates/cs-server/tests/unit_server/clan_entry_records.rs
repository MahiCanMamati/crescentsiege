//! The clan records a member gets on entering the world (TST-007): `ClanInfo` and `ClanRelations`.
use cs_bot::proto::{ClanRelationKind, ServerMessage};

use super::clans::{Social, link_alliance, seed_clan};
use super::*;

/// CSS-012, CSS-072: on entry a member gets `ClanInfo` (its clan's record, `alliance_leader` set
/// only for the clan that leads an alliance) and `ClanRelations` (the other clans of its
/// alliance; none outside an alliance, however many other clans have none).
#[tokio::test]
async fn css_072_entry_records_name_the_alliance_leader_and_only_allied_clans() {
    let _timed = Timed::start("css_072_entry_records");
    let clans = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seeded = clans.clone();
    let f = Social::launch(
        Content::new().part("social", ""),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1), ("Dana", 1, 1)],
        move |db, ids| {
            let blue = seed_clan(db, &ids[0..=0], "Blue");
            let gold = seed_clan(db, &ids[1..=1], "Gold");
            let grey = seed_clan(db, &ids[2..=2], "Grey");
            let red = seed_clan(db, &ids[3..=3], "Red");
            link_alliance(db, gold, red);
            seeded.lock().unwrap().extend([blue, gold, grey, red]);
        },
    )
    .await;
    let ids = clans.lock().unwrap().clone();
    let (blue, gold, red) = (ids[0], ids[1], ids[3]);
    for (index, clan, leader, allies) in [
        (0, blue, false, vec![]),
        (1, gold, true, vec![red]),
        (3, red, false, vec![gold]),
    ] {
        let (_bot, _, entry) = f.enter_with_entry(index).await;
        let info = entry
            .social_events
            .iter()
            .find_map(|message| match message {
                ServerMessage::ClanInfo(info) => info.clan.clone(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{index}: no ClanInfo in {:?}", entry.social_events));
        assert_eq!(
            (info.id, info.alliance_leader),
            (clan, leader),
            "{index}: {info:?}"
        );
        let relations = entry
            .social_events
            .iter()
            .find_map(|message| match message {
                ServerMessage::ClanRelations(relations) => Some(relations.relations.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{index}: no ClanRelations in {:?}", entry.social_events));
        let listed: Vec<_> = relations
            .iter()
            .map(|relation| (relation.clan, relation.kind))
            .collect();
        let expected: Vec<_> = allies
            .iter()
            .map(|&ally| (ally, ClanRelationKind::Alliance))
            .collect();
        assert_eq!(listed, expected, "{index}");
    }
    f.world.harness.shutdown().await.unwrap();
}
