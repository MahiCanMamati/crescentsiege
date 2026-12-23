//! Q-2193's event actions for the runner's party and clan (specs/48 NQS-022): `take_item`'s `for`
//! and `whole_place`, `teleport`'s `for` and `for_zones`, and `national_points`, run by a game
//! master's `event <id> <name>` on the running server with synthetic content. Members in another
//! zone are reached through that zone; members of the runner's own zone through its own mailbox.

use cs_bot::proto::{InventoryReason, PartyAnswer, PartyInvite};

use super::clans::{Player, Social, seed_clan, seed_gm, seed_state};
use super::npc_events::talk_content;
use super::*;

const EVENTS: &str = "
[[event]]
id=10
do=[{op='take_item',item=501,count=2,for='party'}]
[[event]]
id=11
do=[{op='take_item',item=501,whole_place=true,for='party_all'}]
[[event]]
id=12
do=[{op='teleport',zone=1,position=[20.0,0.0,20.0],spread=0.0,for='party'}]
[[event]]
id=13
do=[{op='teleport',zone=99,position=[4.0,0.0,4.0],for='party'},{op='set_var',name='after',value=1}]
[[event]]
id=14
do=[{op='teleport',zone=99,position=[4.0,0.0,4.0]},{op='set_var',name='self_after',value=1}]
[[event]]
id=15
do=[{op='national_points',amount=5}]
[[event]]
id=16
do=[{op='national_points',amount=-100}]
[[event]]
id=20
do=[{op='teleport',zone=1,position=[20.0,0.0,20.0],spread=0.0,for='clan',for_zones=[2]}]
[[event]]
id=21
do=[{op='teleport',position=[24.0,0.0,24.0],spread=0.0,for='clan'},{op='set_var',name='after',value=1}]
";

/// The characters' level (3) is outside the default party band of a profile without levels.
const PARTY_RULES: &str = "return { party_level_ok = function(_, _, _) return true end }";

fn content() -> Content {
    talk_content(EVENTS, PARTY_RULES, "[party]\ninvite_interval=0.0", "").file(
        "tables/inventory_areas.toml",
        "[[row]]\nid=0\nkey='equipment'\nkind='worn'\n[[row]]\nid=1\nkey='bag'\nkind='bag'\nsize=8\n",
    )
}

/// The game master's run of `event` on `name`, which must not be refused.
async fn run(f: &Social, gm: &mut Bot, event: u32, name: &str) {
    gm.gm_command(&format!("event {event} {name}")).unwrap();
    let result = f
        .receive(gm, |message| match message {
            ServerMessage::GmResult(result) => Some(result),
            _ => None,
        })
        .await;
    assert!(result.ok, "event {event} {name}: {result:?}");
}

/// The bag places of the next script `InventoryUpdate` and the counts they now hold.
async fn taken(f: &Social, bot: &mut Bot) -> Vec<(u16, Option<u32>)> {
    let mut changes = f
        .receive(bot, |message| match message {
            ServerMessage::InventoryUpdate(update) if update.reason == InventoryReason::Script => {
                Some(update.changes)
            }
            _ => None,
        })
        .await
        .into_iter()
        .map(|change| (change.pos.index, change.inst.map(|inst| inst.count)))
        .collect::<Vec<_>>();
    changes.sort_unstable();
    changes
}

/// Nothing `pick` accepts was sent to `bot` before a round trip through its zone.
async fn nothing(bot: &mut Bot, entity: EntityId, what: &str, pick: impl Fn(&ServerMessage) -> bool) {
    let seen = zone_barrier(bot, entity).await;
    assert!(!seen.iter().any(pick), "{what}: {seen:?}");
}

fn teleported(message: &ServerMessage) -> bool {
    matches!(message, ServerMessage::Teleport(_) | ServerMessage::ZoneChange(_))
}

async fn arrived(f: &Social, bot: &mut Bot) -> [f32; 3] {
    f.receive(bot, |message| match message {
        ServerMessage::Teleport(teleport) => Some(teleport.position),
        _ => None,
    })
    .await
}

async fn zone_change(f: &Social, bot: &mut Bot) -> u16 {
    let zone = f
        .receive(bot, |message| match message {
            ServerMessage::ZoneChange(change) => Some(change.zone),
            _ => None,
        })
        .await;
    bot.zone_ready(zone).await.unwrap();
    zone
}

/// `member` joins `leader`'s party (formed by the first join).
async fn join(f: &Social, leader: &Bot, member: &mut Bot, leader_id: CharId, name: &str) {
    leader.party_invite(PartyInvite { name: name.into() }).unwrap();
    f.receive(member, |message| match message {
        ServerMessage::PartyInvited(invite) if invite.from == leader_id.0 => Some(()),
        _ => None,
    })
    .await;
    member
        .party_answer(PartyAnswer {
            from: leader_id.0,
            accept: true,
            blocked: false,
        })
        .unwrap();
    f.receive(member, |message| match message {
        ServerMessage::PartyInfo(_) => Some(()),
        _ => None,
    })
    .await;
}

const PARTY: &[Player] = &[
    ("Lead", 1, 1),
    ("Near", 1, 1),
    ("Far", 1, 2),
    ("Fallen", 1, 1),
    ("Admin", 1, 1),
];

/// NQS-022 (Q-2193): `take_item` `for = party` takes `count` (latest places first) from each living
/// member of the runner's party, in its zone or another, and not from a dead one; `whole_place`
/// with `for = party_all` empties the first place holding the item, whatever its count, of every
/// member, the dead one included. `teleport` `for = party` moves each living member (another
/// zone's through its zone change), not a dead one; a failed arrival check skips the members
/// without failing the action, while `for = self` still fails. `national_points` adds to
/// `points`, floored at 0, leaves `points_month` alone, and the client gets its stats.
#[tokio::test]
async fn nqs_022_q2193_party_takes_teleports_and_national_points() {
    let _timed = Timed::start("nqs_022_q2193_party");
    let f = Social::launch(content(), PARTY, |db, ids| {
        let bag = |id: u8, slots: &[(u16, u32)]| {
            let slots: Vec<_> = slots
                .iter()
                .map(|&(index, count)| {
                    instance(
                        1,
                        index,
                        (1 << 48) + u64::from(id) * 16 + u64::from(index),
                        501,
                        count,
                    )
                })
                .collect();
            seed_state(db, ids[usize::from(id)], |state| state.inventory = slots.into());
        };
        bag(0, &[(0, 3), (1, 2)]);
        bag(1, &[(0, 5), (1, 1)]);
        bag(2, &[(3, 4)]);
        bag(3, &[(0, 2), (1, 7)]);
        seed_state(db, ids[0], |state| {
            state.standing.points = 10;
            state.standing.points_month = 7;
        });
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let (mut lead, _) = f.enter(0).await;
    let (mut near, _) = f.enter(1).await;
    let (mut far, _) = f.enter(2).await;
    let (mut fallen, fallen_entered) = f.enter(3).await;
    let (mut gm, _) = f.enter(4).await;
    for (bot, name) in [(&mut near, "Near"), (&mut far, "Far"), (&mut fallen, "Fallen")] {
        join(&f, &lead, bot, ids[0], name).await;
    }
    f.zone(CombatTestCommand::Kill(fallen_entered.entity)).await;

    // Two from each living member, latest places first.
    run(&f, &mut gm, 10, "Lead").await;
    assert_eq!(taken(&f, &mut lead).await, [(1, None)]);
    assert_eq!(taken(&f, &mut near).await, [(0, Some(4)), (1, None)]);
    assert_eq!(taken(&f, &mut far).await, [(3, Some(2))]);

    // The first place holding the item, emptied, from every member. The dead member's first
    // update since event 10 shows that event 10 took nothing from it.
    run(&f, &mut gm, 11, "Lead").await;
    assert_eq!(taken(&f, &mut lead).await, [(0, None)]);
    assert_eq!(taken(&f, &mut near).await, [(0, None)]);
    assert_eq!(taken(&f, &mut far).await, [(3, None)]);
    assert_eq!(taken(&f, &mut fallen).await, [(0, None)]);

    // Every living member moves; the one in zone 2 changes zone.
    run(&f, &mut gm, 12, "Lead").await;
    assert_eq!(arrived(&f, &mut lead).await, [20.0, 0.0, 20.0]);
    assert_eq!(arrived(&f, &mut near).await, [20.0, 0.0, 20.0]);
    assert_eq!(zone_change(&f, &mut far).await, 1);
    // The dead member's next update comes with no move before it: event 12 skipped it.
    run(&f, &mut gm, 11, "Lead").await;
    let mut moved = false;
    let rest = f
        .receive(&mut fallen, |message| {
            moved |= teleported(&message);
            match message {
                ServerMessage::InventoryUpdate(update) if update.reason == InventoryReason::Script => {
                    Some(update.changes.len())
                }
                _ => None,
            }
        })
        .await;
    assert_eq!((moved, rest), (false, 1), "a dead member");

    // No arrival: the party action goes on, the runner's own fails.
    run(&f, &mut gm, 13, "Lead").await;
    run(&f, &mut gm, 14, "Lead").await;
    let vars = f.saved(ids[0]).await.events.vars;
    assert_eq!(vars.get("after"), Some(&1));
    assert_eq!(vars.get("self_after"), None);

    run(&f, &mut gm, 15, "Lead").await;
    f.receive(&mut lead, |message| {
        matches!(message, ServerMessage::SelfStats(_)).then_some(())
    })
    .await;
    let standing = f.saved(ids[0]).await.standing;
    assert_eq!((standing.points, standing.points_month), (15, 7));
    run(&f, &mut gm, 16, "Lead").await;
    let standing = f.saved(ids[0]).await.standing;
    assert_eq!((standing.points, standing.points_month), (0, 7));
    f.world.harness.shutdown().await.unwrap();
}

const CLAN: &[Player] = &[
    ("Lead", 1, 1),
    ("Mate", 1, 1),
    ("Abroad", 1, 2),
    ("Loner", 1, 1),
    ("Admin", 1, 1),
];

/// NQS-022 (Q-2193): `teleport` `for = clan` moves each online member of the runner's clan whose
/// zone is in `for_zones` (the one in zone 2 only, through its zone change; the runner and the
/// member in zone 1 stay), then, without `for_zones`, every member wherever it is, the runner
/// included, and never one outside the clan; a runner without a clan moves nobody and the action
/// does not fail.
#[tokio::test]
async fn nqs_022_q2193_clan_teleport_filters_members_by_zone() {
    let _timed = Timed::start("nqs_022_q2193_clan");
    let f = Social::launch(content(), CLAN, |db, ids| {
        seed_clan(db, &ids[..3], "Kinfolk");
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let (mut lead, lead_entered) = f.enter(0).await;
    let (mut mate, mate_entered) = f.enter(1).await;
    let (mut abroad, _) = f.enter(2).await;
    let (mut loner, loner_entered) = f.enter(3).await;
    let (mut gm, _) = f.enter(4).await;

    run(&f, &mut gm, 20, "Lead").await;
    assert_eq!(zone_change(&f, &mut abroad).await, 1);
    nothing(
        &mut lead,
        lead_entered.entity,
        "the runner outside for_zones",
        teleported,
    )
    .await;
    nothing(
        &mut mate,
        mate_entered.entity,
        "a member outside for_zones",
        teleported,
    )
    .await;

    run(&f, &mut gm, 21, "Lead").await;
    for bot in [&mut lead, &mut mate, &mut abroad] {
        assert_eq!(arrived(&f, bot).await, [24.0, 0.0, 24.0]);
    }
    nothing(
        &mut loner,
        loner_entered.entity,
        "a character outside the clan",
        teleported,
    )
    .await;

    run(&f, &mut gm, 21, "Loner").await;
    assert_eq!(f.saved(ids[3]).await.events.vars.get("after"), Some(&1));
    nothing(
        &mut loner,
        loner_entered.entity,
        "a runner without a clan",
        teleported,
    )
    .await;
    f.world.harness.shutdown().await.unwrap();
}
