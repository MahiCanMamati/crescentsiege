//! Q-2213's clan event action and clan view (specs/48 NQS-022, specs/49 CSS-065, CSS-071,
//! CSS-078): `clan_tier` with `leave_alliance` and `clear_cloak`, and `clan.ranking` read by a
//! rule, run by a game master's `event <id> <name>` on the running server with synthetic content.

use cs_bot::proto::{ClanEventKind, ClanMethod, ClanNoticeSet, SocialAction, SocialCode};
use cs_server::clans::api::ClanRelation;
use cs_server::server::CombatTestCommand;

use super::clans::{Player, Social, link_alliance, seed_clan, seed_clan_with, seed_gm};
use super::npc_events::talk_content;
use super::*;

const EVENTS: &str = "
[[event]]
id=30
when=[{op='rule',name='ranked_between',args=[1,5]}]
do=[{op='set_var',name='ranked',value=1}]
[[event]]
id=31
do=[{op='rule',name='ranking_of'}]
[[event]]
id=40
do=[{op='clan_tier',tier=2},{op='set_var',name='after',value=1}]
[[event]]
id=41
do=[{op='clan_tier',tier=9},{op='set_var',name='unknown',value=1}]
[[event]]
id=42
do=[{op='clan_tier',tier=2,clear_cloak=true}]
[[event]]
id=43
do=[{op='clan_tier',tier=3,leave_alliance=true},{op='set_var',name='left',value=1}]
";

/// `ranked_between` is a place range check (lo ≤ place ≤ hi); `ranking_of` stores the
/// place the rule sees, or -1 outside a clan.
const RULES: &str = "
return {
  ranked_between = function(c, n, a)
    local place = c.clan and c.clan.ranking
    return place ~= nil and place >= a[1] and place <= a[2]
  end,
  ranking_of = function(c)
    return {{op='set_var', name='ranking', value=(c.clan and c.clan.ranking) or -1}}
  end,
}
";

/// Tier 2 lacks every feature but `donate`; tiers 1 and 3 have them all.
const TIERS: &str = "
[[row]]
id=1
features=['symbol','alliance','donate','points_method','clan_war','clan_battle']
[[row]]
id=2
features=['donate']
[[row]]
id=3
features=['symbol','alliance','donate','points_method','clan_war','clan_battle']
";

const PLAYERS: &[Player] = &[
    ("Lead", 1, 1),
    ("Mate", 1, 1),
    ("Other", 1, 1),
    ("Loner", 1, 1),
    ("Admin", 1, 1),
];

fn content() -> Content {
    talk_content(EVENTS, RULES, "", "").file("tables/clan_tiers.toml", TIERS)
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

async fn var(f: &Social, id: CharId, name: &str) -> Option<i64> {
    f.saved(id).await.events.vars.get(name).copied()
}

/// CSS-078 (Q-2213, Q-2215): a rule reads `clan.ranking`, the clan's stored CSS-092 place as a
/// u16: 3 for a ranked clan (inside `ranked_between 1 5`), 300 for one ranked past the tag's u8
/// (outside it), 0 for an unranked clan (outside it), and no clan at all for a character outside
/// one.
#[tokio::test]
async fn css_078_q2213_rules_read_the_clan_ranking() {
    let _timed = Timed::start("css_078_q2213_ranking");
    let f = Social::launch(content(), PLAYERS, |db, ids| {
        seed_clan_with(db, &ids[..1], "Ranked", |clan, _| clan.ranking = 3);
        seed_clan(db, &ids[1..2], "Unranked");
        seed_clan_with(db, &ids[2..3], "Far", |clan, _| clan.ranking = 300);
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let _lead = f.enter(0).await;
    let _mate = f.enter(1).await;
    let _other = f.enter(2).await;
    let _loner = f.enter(3).await;
    let (mut gm, _) = f.enter(4).await;
    for name in ["Lead", "Mate", "Other", "Loner"] {
        run(&f, &mut gm, 30, name).await;
        run(&f, &mut gm, 31, name).await;
    }
    assert_eq!(var(&f, ids[0], "ranked").await, Some(1), "the ranked clan");
    assert_eq!(var(&f, ids[0], "ranking").await, Some(3), "the ranked clan");
    assert_eq!(var(&f, ids[1], "ranked").await, None, "an unranked clan");
    assert_eq!(var(&f, ids[1], "ranking").await, Some(0), "an unranked clan");
    assert_eq!(var(&f, ids[2], "ranked").await, None, "a clan ranked 300th");
    assert_eq!(var(&f, ids[2], "ranking").await, Some(300), "a clan ranked 300th");
    assert_eq!(var(&f, ids[3], "ranked").await, None, "no clan");
    assert_eq!(var(&f, ids[3], "ranking").await, Some(-1), "no clan");
    f.world.harness.shutdown().await.unwrap();
}

/// NQS-022, CSS-065 (Q-2213): `clan_tier` sets the runner's clan's tier as CSS-065 changes one:
/// stored, `ClanInfo` and `ClanEvent { tier }` to the members, `EntitySocial` to the viewers,
/// and the automatic points method the new tier lacks falls back to `free`. `clear_cloak` gives
/// cloak and cloak colour 0, sent as a cloak change. An unknown tier, or a runner without a clan, changes nothing
/// and the next action still runs.
#[tokio::test]
async fn nqs_022_q2213_clan_tier_sets_the_tier_and_clears_the_cloak() {
    let _timed = Timed::start("nqs_022_q2213_clan_tier");
    let f = Social::launch(content(), PLAYERS, |db, ids| {
        seed_clan_with(db, &ids[..2], "Blue", |clan, _| clan.automatic = true);
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let (mut lead, lead_entered) = f.enter(0).await;
    let (mut mate, mate_entered) = f.enter(1).await;
    let (mut loner, loner_entered) = f.enter(3).await;
    let (mut gm, _) = f.enter(4).await;
    let api = f.clans();
    let blue = api.membership(ids[0]).unwrap().clan;
    let lead_tag = |message: &ServerMessage| match message {
        ServerMessage::EntitySocial(update) if update.id == lead_entered.entity => update.social.clan.clone(),
        _ => None,
    };

    run(&f, &mut gm, 40, "Lead").await;
    assert_eq!(var(&f, ids[0], "after").await, Some(1));
    let mut info = None;
    let tier = f
        .receive(&mut mate, |message| match message {
            ServerMessage::ClanInfo(update) => {
                if let Some(clan) = update.clan.filter(|clan| clan.tier == 2) {
                    info.get_or_insert(clan);
                }
                None
            }
            ServerMessage::ClanEvent(event) if event.kind == ClanEventKind::Tier => Some(event),
            _ => None,
        })
        .await;
    assert_eq!(tier.value, Some(2));
    let info = info.expect("the new tier's clan record before the tier event");
    assert_eq!(info.method, ClanMethod::Free, "points_method stops with the tier");
    let tier = f.clan_event(&mut lead, ClanEventKind::Tier).await;
    assert_eq!(tier.value, Some(2));
    let tag = f
        .receive(&mut loner, |message| {
            lead_tag(&message).filter(|tag| tag.tier == 2)
        })
        .await;
    assert_eq!(tag.id, blue);
    assert_eq!(api.membership(ids[0]).unwrap().tier, 2);
    let stored = f.stored_clan("Blue").await.unwrap();
    assert_eq!((stored.tier, stored.automatic), (2, false));

    // A tier with no `clan_tiers` row: nothing, and the next action runs.
    run(&f, &mut gm, 41, "Lead").await;
    assert_eq!(var(&f, ids[0], "unknown").await, Some(1));
    let seen = zone_barrier(&mut mate, mate_entered.entity).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::ClanEvent(_) | ServerMessage::ClanInfo(_))),
        "an unknown tier: {seen:?}"
    );
    assert_eq!(f.stored_clan("Blue").await.unwrap().tier, 2);

    // `clear_cloak`: the cloak set through the interface becomes 0.
    api.set_cloak(blue, 7, 0x0011_2233).await.unwrap();
    f.receive(&mut loner, |message| {
        lead_tag(&message).filter(|tag| tag.cloak == 7)
    })
    .await;
    f.receive(&mut mate, |message| match message {
        ServerMessage::ClanInfo(update) => update.clan.filter(|clan| clan.cloak == 7),
        _ => None,
    })
    .await;
    run(&f, &mut gm, 42, "Lead").await;
    let cleared = f
        .receive(&mut mate, |message| match message {
            ServerMessage::ClanInfo(update) => update.clan,
            _ => None,
        })
        .await;
    assert_eq!((cleared.cloak, cleared.cloak_colour, cleared.tier), (0, 0, 2));
    let tag = f.receive(&mut loner, |message| lead_tag(&message)).await;
    assert_eq!((tag.cloak, tag.cloak_colour), (0, 0));
    let stored = f.stored_clan("Blue").await.unwrap();
    assert_eq!((stored.cloak, stored.cloak_colour), (0, 0));

    // A runner without a clan: nothing, and the next action runs.
    run(&f, &mut gm, 40, "Loner").await;
    assert_eq!(var(&f, ids[3], "after").await, Some(1));
    let seen = zone_barrier(&mut loner, loner_entered.entity).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::ClanEvent(_) | ServerMessage::ClanInfo(_))),
        "a runner without a clan: {seen:?}"
    );
    assert!(api.membership(ids[3]).is_none());
    f.world.harness.shutdown().await.unwrap();
}

/// NQS-022, CSS-071 (Q-2213): `clan_tier` with `leave_alliance` takes the runner's clan out of
/// its alliance as CSS-071's leave does, even when the new tier allows alliances: the two other
/// clans stay allied, the members of every clan concerned get `ClanRelations`, and the clan's
/// stored tier and alliance change.
#[tokio::test]
async fn nqs_022_q2213_clan_tier_leaves_the_alliance() {
    let _timed = Timed::start("nqs_022_q2213_leave_alliance");
    let f = Social::launch(content(), PLAYERS, |db, ids| {
        let blue = seed_clan(db, &ids[..1], "Blue");
        let gold = seed_clan(db, &ids[1..2], "Gold");
        let green = seed_clan(db, &ids[2..3], "Green");
        link_alliance(db, blue, gold);
        link_alliance(db, blue, green);
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let (mut lead, _) = f.enter(0).await;
    let (mut mate, _) = f.enter(1).await;
    let _other = f.enter(2).await;
    let (mut gm, _) = f.enter(4).await;
    let api = f.clans();
    let [blue, gold, green] = [0, 1, 2].map(|index| api.membership(ids[index]).unwrap().clan);
    assert_eq!(api.membership(ids[1]).unwrap().alliance, Some(blue));

    run(&f, &mut gm, 43, "Mate").await;
    assert_eq!(var(&f, ids[1], "left").await, Some(1));
    f.receive(&mut mate, |message| match message {
        ServerMessage::ClanRelations(update) => update.relations.is_empty().then_some(()),
        _ => None,
    })
    .await;
    let tier = f.clan_event(&mut mate, ClanEventKind::Tier).await;
    assert_eq!(tier.value, Some(3));
    f.receive(&mut lead, |message| match message {
        ServerMessage::ClanRelations(update) => {
            (!update.relations.iter().any(|relation| relation.clan == gold)).then_some(())
        }
        _ => None,
    })
    .await;
    let membership = api.membership(ids[1]).unwrap();
    assert_eq!((membership.tier, membership.alliance), (3, None));
    assert_eq!(api.relation(gold, blue), ClanRelation::None);
    assert_eq!(api.relation(green, blue), ClanRelation::Allied);
    let stored = f.stored_clan("Gold").await.unwrap();
    assert_eq!((stored.tier, stored.alliance), (3, 0));
    assert_eq!(f.stored_clan("Green").await.unwrap().alliance, blue);
    f.world.harness.shutdown().await.unwrap();
}

/// NQS-022, CSS-065 (Q-2215): a `clan_tier` made while another write of the clan is in flight
/// (a notice whose storage reply the zone holds) waits instead of being dropped, and lands once
/// that write has ended: the stored tier, then `ClanEvent { tier }` to the members.
#[tokio::test]
async fn nqs_022_q2215_clan_tier_waits_for_a_clan_write_in_flight() {
    let _timed = Timed::start("nqs_022_q2215_busy");
    let f = Social::launch(content(), PLAYERS, |db, ids| {
        seed_clan(db, &ids[..2], "Blue");
        seed_gm(db, "Admin", GmLevel::GameMaster);
    })
    .await;
    let ids = f.ids.clone();
    let (mut lead, _) = f.enter(0).await;
    let (mut mate, _) = f.enter(1).await;
    let (mut gm, _) = f.enter(4).await;
    let api = f.clans();

    f.world.zone(CombatTestCommand::HoldClanWrites(true)).await;
    lead.clan_notice_set(ClanNoticeSet { text: "Hold".into() })
        .unwrap();
    timeout(WATCHDOG, async {
        while !api.retained_for_test(ids[0]).contains(&"busy characters") {
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the notice write is in flight");
    run(&f, &mut gm, 40, "Lead").await;
    assert_eq!(var(&f, ids[0], "after").await, Some(1));
    assert_eq!(api.waiting_tiers_for_test(), 1, "the change waits");
    assert_eq!(api.membership(ids[0]).unwrap().tier, 1);

    f.world.zone(CombatTestCommand::HoldClanWrites(false)).await;
    f.result(&mut lead, SocialAction::ClanNotice, SocialCode::Ok)
        .await;
    let tier = f.clan_event(&mut mate, ClanEventKind::Tier).await;
    assert_eq!(tier.value, Some(2));
    assert_eq!(api.waiting_tiers_for_test(), 0);
    assert_eq!(api.membership(ids[0]).unwrap().tier, 2);
    let stored = f.stored_clan("Blue").await.unwrap();
    assert_eq!((stored.tier, stored.notice.as_str()), (2, "Hold"));
    f.world.harness.shutdown().await.unwrap();
}
