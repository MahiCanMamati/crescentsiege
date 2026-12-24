//! CSS-037, Q-2241 on the running server (TST-007, TST-045): a member's departure lands while a
//! clan write that carries the member's earlier record is pending, on the clan service's test
//! clock, in the same last-online second and in a later one.
use cs_bot::proto::{ClanSetDuty, ClientMessage, ReturnToCharacterSelect, SocialAction, SocialCode};

use super::clan_requests::{OnFile, held, holding};
use super::clans::{seed_clan_with, seed_gm};
use super::*;

/// The clan service's last-online clock at entry, and Bobby's seeded last online.
const T: i64 = 1_000_000;

/// The chief may appoint duty 3.
const DUTIES: &str = "
[[row]]
id=1
chief=true
sort=0
permissions=['invite','remove','appoint','notice','disband','transfer']
[[row]]
id=2
sort=100
[[row]]
id=3
sort=10
appointable=true
";

/// Bobby's `(level, class, last online)` in the clan service's memory, from the GM clan report.
async fn bobby_in_memory(f: &OnFile, gm: &mut Bot) -> (u16, u16, i64) {
    gm.gm_command("clan info Blue").unwrap();
    let report = message_ticked(&f.world, gm, |message| match message {
        ServerMessage::GmResult(reply) => Some(reply),
        _ => None,
    })
    .await;
    assert!(report.ok, "{report:?}");
    let line = report
        .text
        .lines()
        .find(|line| line.starts_with("Bobby ("))
        .unwrap_or_else(|| panic!("no Bobby row in {report:?}"));
    let field = |key: &str| -> i64 {
        let start = line.find(key).unwrap_or_else(|| panic!("no {key} in {line}")) + key.len();
        line[start..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|digits| digits.parse().ok())
            .unwrap_or_else(|| panic!("no number after {key} in {line}"))
    };
    let small = |key: &str| u16::try_from(field(key)).unwrap();
    (small("level "), small("class "), field("last online "))
}

/// Alice (chief, GM) and Bobby (seeded last online `T`) enter at `T`. Bobby's character goes to
/// level 1 while its clan record keeps the entry's level 3. Alice appoints Bobby while the database
/// is locked, so that write, carrying Bobby's record as of the entry, stays pending; the clock
/// moves `gap` seconds and Bobby leaves the world; then the write completes. Returns Bobby's
/// in-memory `(level, class, last online)` and what the member list shows.
async fn departure_beside_pending_record(gap: i64) -> ((u16, u16, i64), (u16, u16, bool)) {
    let f = OnFile::launch(
        Content::new().file("tables/clan_duties.toml", DUTIES),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan_with(db, ids, "Blue", |_, members| {
                members[1].last_online = T;
            });
            seed_gm(db, "Alice", GmLevel::GameMaster);
        },
    )
    .await;
    let clock = f.clans().set_clock_for_test(T);
    let (mut a, _) = f.enter(0).await;
    let (b, _) = f.enter(1).await;
    assert_eq!(bobby_in_memory(&f, &mut a).await, (3, 1, T));
    a.gm_command("level 1 Bobby").unwrap();
    let levelled = message_ticked(&f.world, &mut a, |message| match message {
        ServerMessage::GmResult(reply) => Some(reply),
        _ => None,
    })
    .await;
    assert!(levelled.ok, "{levelled:?}");
    assert_eq!(bobby_in_memory(&f, &mut a).await, (3, 1, T));

    let bobby = f.ids[1];
    let api = f.clans();
    holding(&f, async || {
        a.clan_set_duty(ClanSetDuty {
            name: "Bobby".into(),
            duty: 3,
        })
        .unwrap();
        held(&f, 1).await;
        clock.advance_secs(gap);
        b.send(ClientMessage::ReturnToCharacterSelect(ReturnToCharacterSelect {}))
            .unwrap();
        timeout(WATCHDOG, async {
            while api.retained_for_test(bobby).contains(&"online") {
                f.world.tick(1).await.unwrap();
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Bobby leaves the world while the write is pending");
    })
    .await;
    f.result(&mut a, SocialAction::ClanDuty, SocialCode::Ok).await;
    assert_eq!(api.membership(bobby).unwrap().duty, 3);
    let memory = bobby_in_memory(&f, &mut a).await;

    a.clan_members_request().unwrap();
    let list = message_ticked(&f.world, &mut a, |message| match message {
        ServerMessage::ClanMembers(list) => Some(list),
        _ => None,
    })
    .await;
    let row = list
        .members
        .iter()
        .find(|member| member.name == "Bobby")
        .unwrap_or_else(|| panic!("no Bobby in {list:?}"));
    let shown = (row.level, row.class, row.online);
    drop((a, b));
    f.world.harness.shutdown().await.unwrap();
    (memory, shown)
}

/// CSS-037, Q-2241: a departure and a pending clan write's earlier record of the member, in the
/// same last-online second, keep the departure's level, class and last online (the record in
/// memory), not the pending record's level 3.
#[tokio::test]
async fn css_037_q2241_same_second_tie_keeps_the_departure_record() {
    let _timed = Timed::start("css_037_q2241_tie");
    let (memory, shown) = departure_beside_pending_record(0).await;
    assert_eq!(memory, (1, 1, T));
    assert_eq!(shown, (1, 1, false));
}

/// CSS-037: a departure a second after the pending record's last online is the later one and
/// is kept.
#[tokio::test]
async fn css_037_q2241_later_departure_keeps_the_departure_record() {
    let _timed = Timed::start("css_037_q2241_later");
    let (memory, shown) = departure_beside_pending_record(1).await;
    assert_eq!(memory, (1, 1, T + 1));
    assert_eq!(shown, (1, 1, false));
}
