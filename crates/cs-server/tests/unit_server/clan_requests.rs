//! specs/49 clan requests on the running server (TST-007, TST-040, TST-045): the cases the
//! mutation pass over `clans/requests.rs` found unpinned, on the in-process harness of `clans.rs`.

use std::sync::{Arc, Mutex as StdMutex};

use cs_bot::proto::{
    ClanEventKind, ClanNoticeSet, ClanRemove, ClanSetDuty, ClanTransfer, ClanWarAnswer, ClanWarDeclare,
    ClanWarKind, ClanWarPhase, ClientMessage, DeleteCharacterReason, SocialAction, SocialCode, SymbolUpload,
};
use cs_storage::{SqliteStorage, Storage};
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::{Layer, filter::filter_fn, layer::SubscriberExt};

use super::clans::{
    Social, answer, clan_create, link_alliance, seed_clan, seed_clan_with, seed_gm, seed_state,
    to_character_select,
};
use super::war_arenas::ticking;
use super::*;

fn social(text: &str) -> Content {
    Content::new().part("social", text)
}

/// The log lines of one tracing target, as the server's log file would hold them.
#[derive(Clone, Default)]
struct Audit(Arc<StdMutex<Vec<u8>>>);

impl std::io::Write for Audit {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut *self.0.lock().unwrap(), data)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Audit {
    fn subscriber(&self, target: &'static str) -> impl tracing::Subscriber + use<> {
        let writer = self.clone();
        tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .with_filter(filter_fn(move |metadata| metadata.target() == target)),
        )
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// The rule refuses nation 2 and level 2 with a code each, level 4 with `other`, and allows the
/// rest.
const CREATE_RULE: &str = "return { clan_create_allowed = function(character)
  if character.nation == 2 then return 'not_allowed' end
  if character.level == 2 then return 'full' end
  if character.level == 4 then return 'other' end
  return 'ok'
end }";

/// CSS-022, CSS-140, CSS-150: the rule `clan_create_allowed` answers a `ClanCreate` with the
/// code it returns, after the membership check and before the level check;
/// `ok` creates the clan; only an `other` is logged.
#[tokio::test]
async fn css_022_150_create_rule_codes_refuse_in_order_and_other_is_logged() {
    let _timed = Timed::start("css_022_150_create_rule");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::css_022_150_create_rule_codes_refuse_in_order_and_other_is_logged"
    )) {
        return;
    }
    let audit = Audit::default();
    let f = Social::launch(
        social("[clans]\ncreate_level=3\n").file("profile/rules/clan_create_allowed.luau", CREATE_RULE),
        &[
            ("Alice", 1, 1),
            ("Bobby", 2, 1),
            ("Carol", 1, 1),
            ("Dave", 1, 1),
            ("Erin", 2, 1),
        ],
        |db, ids| {
            seed_state(db, ids[2], |state| state.level = 2);
            seed_state(db, ids[3], |state| state.level = 4);
            seed_clan(db, &ids[4..], "Red");
        },
    )
    .with_subscriber(audit.subscriber("cs_server::clans::requests"))
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, _) = f.enter(2).await;
    let (mut d, _) = f.enter(3).await;
    let (mut e, _) = f.enter(4).await;
    // Membership is checked before the rule.
    clan_create(&e, "Green");
    f.result(&mut e, SocialAction::ClanCreate, SocialCode::AlreadyInClan)
        .await;
    clan_create(&b, "Grey");
    f.result(&mut b, SocialAction::ClanCreate, SocialCode::NotAllowed)
        .await;
    // The rule comes before the level check (Carol is below `create_level`).
    clan_create(&c, "Gold");
    f.result(&mut c, SocialAction::ClanCreate, SocialCode::Full).await;
    assert!(!audit.text().contains("returned other"), "{}", audit.text());
    clan_create(&d, "Pink");
    f.result(&mut d, SocialAction::ClanCreate, SocialCode::Other)
        .await;
    let logged = audit.text();
    assert_eq!(
        logged.matches("clan_create_allowed returned other").count(),
        1,
        "{logged}"
    );
    assert!(logged.contains(&f.ids[3].to_string()), "{logged}");
    f.create(&mut a, "Blue").await;
    assert!(f.clans().membership(f.ids[0]).is_some());
    for index in 1..4 {
        assert!(f.clans().membership(f.ids[index]).is_none());
    }
    f.world.harness.shutdown().await.unwrap();
}

/// The clan's grade is its member count.
const MEMBERS_GRADE: &str = "return { clan_grade = function(clan) return clan.members end }";

/// The grade of the stored clan `name` and the next `ClanEvent { tier }` `bot` gets.
async fn regraded(f: &Social, bot: &mut Bot, name: &str) -> u8 {
    f.clan_event(bot, ClanEventKind::Tier).await;
    f.stored_clan(name).await.unwrap().grade
}

/// CSS-033, CSS-031, CSS-065: removing a member and a member joining change the member count,
/// so `clan_grade` runs again; the new grade is stored and announced with `ClanEvent { tier }`.
#[tokio::test]
async fn css_065_removal_and_join_regrade_the_clan() {
    let _timed = Timed::start("css_065_regrade");
    let f = Social::launch(
        Content::new().file("profile/rules/clan_grade.luau", MEMBERS_GRADE),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1), ("Dave", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, bobby) = f.enter(1).await;
    assert_eq!(f.stored_clan("Blue").await.unwrap().grade, 5);
    a.clan_remove(ClanRemove { name: "Bobby".into() }).unwrap();
    // The tier event comes before the remover's result.
    assert_eq!(regraded(&f, &mut a, "Blue").await, 3);
    f.result(&mut a, SocialAction::ClanRemove, SocialCode::Ok).await;
    let invite = f.invite(&a, &mut b, bobby.entity).await;
    answer(&b, invite, true);
    assert_eq!(regraded(&f, &mut a, "Blue").await, 4);
    f.result(&mut b, SocialAction::ClanJoin, SocialCode::Ok).await;
    assert_eq!(f.clans().membership(f.ids[0]).unwrap().grade, 4);
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-013, CSS-050: a notice of exactly `clans.notice_max` bytes is kept; one byte more is
/// refused `too_long`.
#[tokio::test]
async fn css_050_a_notice_of_exactly_notice_max_bytes_is_kept() {
    let _timed = Timed::start("css_050_notice_max");
    let f = Social::launch(
        social("[clans]\nnotice_max=12\n"),
        &[("Alice", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    // Twelve bytes in ten characters.
    let notice = "Grüße 1234";
    assert_eq!(notice.len(), 12);
    a.clan_notice_set(ClanNoticeSet { text: notice.into() }).unwrap();
    f.result(&mut a, SocialAction::ClanNotice, SocialCode::Ok).await;
    assert_eq!(f.stored_clan("Blue").await.unwrap().notice, notice);
    a.clan_notice_set(ClanNoticeSet {
        text: format!("{notice}!"),
    })
    .unwrap();
    f.result(&mut a, SocialAction::ClanNotice, SocialCode::TooLong)
        .await;
    assert_eq!(f.stored_clan("Blue").await.unwrap().notice, notice);
    f.world.harness.shutdown().await.unwrap();
}

/// A harness on a database file beside the test, so a test can make the server's clan writes
/// fail with a trigger or hold them back with a lock (a temporary file is local I/O, which
/// TST-007 allows). Players are seeded as [`Social::launch`] seeds them.
pub(super) struct OnFile {
    pub(super) world: World,
    pub(super) ids: Vec<CharId>,
    names: Vec<&'static str>,
    db: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl OnFile {
    pub(super) async fn launch(
        content: Content,
        players: &[super::clans::Player],
        prepare: impl FnOnce(&SqliteStorage, &[CharId]),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cs.db");
        let ids = {
            let store = SqliteStorage::open_default(&db).unwrap();
            let config = cs_storage::password::PasswordHashConfig {
                memory_kib: 64,
                iterations: 1,
                parallelism: 1,
                ..Default::default()
            };
            let ids: Vec<_> = players
                .iter()
                .map(|&(name, nation, zone)| {
                    let hash = cs_storage::password::hash(PASSWORD, &config).unwrap();
                    let account = store.create_account(name, &hash).unwrap();
                    store
                        .create_character(&NewCharacter {
                            account_id: account.id,
                            world: WORLD,
                            slot: 0,
                            name: name.to_owned(),
                            nation,
                            race: 1,
                            class: 1,
                            appearance: vec![],
                            state: CharacterState {
                                level: 3,
                                zone,
                                position: [4.0, 0.0, 4.0],
                                hp: 100,
                                mp: 30,
                                money: 100,
                                ..CharacterState::default()
                            },
                        })
                        .unwrap()
                        .id
                })
                .collect();
            prepare(&store, &ids);
            ids
        };
        // A write the test holds back with a lock on the database is retried until the test
        // lets it through (a few seconds), not given up after the default three retries.
        let world = World::start_on_file(
            content,
            |config| {
                config.storage.task.max_write_retries = 100;
                config.storage.task.initial_retry_backoff = Duration::from_millis(20);
                config.storage.task.max_retry_backoff = Duration::from_millis(50);
            },
            &db,
        )
        .await;
        Self {
            world,
            ids,
            names: players.iter().map(|player| player.0).collect(),
            db,
            _dir: dir,
        }
    }

    pub(super) async fn enter(&self, index: usize) -> (Bot, cs_bot::proto::EnterWorld) {
        let (mut bot, _) = self.world.world_session(self.names[index]).await;
        let entered = bot.select_character(self.ids[index].0).await.unwrap();
        bot.zone_ready(entered.zone).await.unwrap();
        (bot, entered)
    }

    /// Runs `sql` (a trigger) on the database beside the server.
    fn execute(&self, sql: &str) {
        rusqlite::Connection::open(&self.db)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    pub(super) async fn result(&self, bot: &mut Bot, action: SocialAction, code: SocialCode) {
        let result = message_ticked(&self.world, bot, |message| match message {
            ServerMessage::SocialResult(result) if result.action == action => Some(result),
            _ => None,
        })
        .await;
        assert_eq!(result.code, code, "{result:?}");
    }

    pub(super) fn clans(&self) -> cs_server::clans::api::ClanService {
        self.world.server().clans(WORLD).unwrap()
    }
}

/// Every later write of the clan table fails.
const FAIL_CLAN_WRITES: &str = "
CREATE TRIGGER fail_clan_insert BEFORE INSERT ON clans
BEGIN SELECT RAISE(ABORT, 'test clan write failure'); END;
CREATE TRIGGER fail_clan_update BEFORE UPDATE ON clans
BEGIN SELECT RAISE(ABORT, 'test clan write failure'); END;";

/// CSS-140, CSS-143, CSS-156: a clan write that fails answers the request with `other` under its
/// own action (create, duty, transfer, notice, disband) and changes nothing.
#[tokio::test]
async fn css_156_a_failed_clan_write_answers_other_under_its_action() {
    let _timed = Timed::start("css_156_failed_writes");
    let f = OnFile::launch(
        Content::new(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..2], "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (_b, _) = f.enter(1).await;
    let (mut c, _) = f.enter(2).await;
    f.execute(FAIL_CLAN_WRITES);
    clan_create(&c, "Green");
    f.result(&mut c, SocialAction::ClanCreate, SocialCode::Other)
        .await;
    assert!(f.clans().membership(f.ids[2]).is_none());
    a.clan_set_duty(ClanSetDuty {
        name: "Bobby".into(),
        duty: 2,
    })
    .unwrap();
    f.result(&mut a, SocialAction::ClanDuty, SocialCode::Other).await;
    a.clan_transfer(ClanTransfer { name: "Bobby".into() }).unwrap();
    f.result(&mut a, SocialAction::ClanTransfer, SocialCode::Other)
        .await;
    a.clan_notice_set(ClanNoticeSet { text: "Hi".into() }).unwrap();
    f.result(&mut a, SocialAction::ClanNotice, SocialCode::Other)
        .await;
    a.clan_disband().unwrap();
    f.result(&mut a, SocialAction::ClanDisband, SocialCode::Other)
        .await;
    let api = f.clans();
    assert_eq!(api.membership(f.ids[0]).unwrap().duty, 1);
    assert_eq!(api.membership(f.ids[1]).unwrap().duty, 2);
    f.world.harness.shutdown().await.unwrap();
}

/// Duty 3 holds at most one member.
const ONE_DEPUTY: &str = "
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
max=1
";

/// CSS-010, CSS-035: a transfer that would give the old chief `clans.transfer_old_duty` while
/// that duty's `max` is held is refused `clan_full`; with room, the old chief takes it.
#[tokio::test]
async fn css_035_transfer_respects_the_old_duty_max() {
    let _timed = Timed::start("css_035_old_duty_max");
    let f = Social::launch(
        social("[clans]\ntransfer_old_duty=3\ntransfer_online=false\n")
            .file("tables/clan_duties.toml", ONE_DEPUTY),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let duty = |index: usize| f.clans().membership(f.ids[index]).unwrap().duty;
    let set = async |bot: &mut Bot, duty: u8| {
        bot.clan_set_duty(ClanSetDuty {
            name: "Carol".into(),
            duty,
        })
        .unwrap();
        f.result(bot, SocialAction::ClanDuty, SocialCode::Ok).await;
    };
    set(&mut a, 3).await;
    a.clan_transfer(ClanTransfer { name: "Bobby".into() }).unwrap();
    f.result(&mut a, SocialAction::ClanTransfer, SocialCode::ClanFull)
        .await;
    assert_eq!((duty(0), duty(1), duty(2)), (1, 2, 3));
    set(&mut a, 2).await;
    a.clan_transfer(ClanTransfer { name: "Bobby".into() }).unwrap();
    f.result(&mut a, SocialAction::ClanTransfer, SocialCode::Ok).await;
    assert_eq!((duty(0), duty(1), duty(2)), (3, 1, 2));
    f.world.harness.shutdown().await.unwrap();
}

/// Refunds on (`clans.points_counter` and `clan_leave_refund`), and a clan of one member demoted
/// to tier 2, which has no `alliance`.
fn demotion_content() -> Content {
    social("[clans]\npoints_counter='clan_credit'\n")
        .file("tables/stats.toml", "[[row]]\nid=31\nkey='clan_credit'")
        .file(
            "tables/clan_tiers.toml",
            "[[row]]\nid=1\nfeatures=['alliance','donate']\n[[row]]\nid=2\nfeatures=['donate']",
        )
        .file(
            "profile/rules/clan_points.luau",
            "return {
  clan_leave_refund = function(character, clan, donated) return donated end,
  clan_tier = function(clan) if clan.members >= 2 then return 1 end return 2 end,
}",
        )
}

/// CSS-061, CSS-065, CSS-071: with refunds on (`clans.points_counter` and `clan_leave_refund`),
/// a member's leave that demotes the clan to a tier without `alliance` takes the clan out of
/// the alliance it led, in the refund's write.
#[tokio::test]
async fn css_065_071_a_refunded_leave_that_demotes_the_clan_dissolves_its_alliance() {
    let _timed = Timed::start("css_065_071_refund_demotion");
    let f = Social::launch(
        demotion_content(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            let blue = seed_clan(db, &ids[..2], "Blue");
            let gold = seed_clan(db, &ids[2..], "Gold");
            link_alliance(db, blue, gold);
        },
    )
    .await;
    let (_a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let api = f.clans();
    let blue = api.membership(f.ids[0]).unwrap().clan;
    assert_eq!(api.membership(f.ids[2]).unwrap().alliance, Some(blue));
    b.clan_leave().unwrap();
    f.result(&mut b, SocialAction::ClanLeave, SocialCode::Ok).await;
    let alice = api.membership(f.ids[0]).unwrap();
    assert_eq!((alice.tier, alice.alliance), (2, None));
    assert!(api.membership(f.ids[2]).unwrap().alliance.is_none());
    let stored = f.stored_clan("Blue").await.unwrap();
    assert_eq!((stored.tier, stored.alliance), (2, 0));
    assert_eq!(f.stored_clan("Gold").await.unwrap().alliance, 0);
    f.world.harness.shutdown().await.unwrap();
}

/// Refunds on: clan points on the stat `clan_credit`, every donation refunded.
fn refund_content() -> Content {
    social("[clans]\npoints_counter='clan_credit'\n")
        .file("tables/stats.toml", "[[row]]\nid=31\nkey='clan_credit'")
        .file(
            "profile/rules/clan_points.luau",
            "return { clan_leave_refund = function(character, clan, donated) return donated end }",
        )
}

/// CSS-061, CSS-156: a leave that takes the refund path holds its character while its write is
/// pending (here held back by a lock on the database), so a second request of that character is
/// answered `busy`; the leave then completes once.
#[tokio::test]
async fn css_156_a_refunded_leave_holds_its_character_until_written() {
    let _timed = Timed::start("css_156_refund_pending");
    let f = OnFile::launch(
        refund_content(),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (_a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let lock = rusqlite::Connection::open(&f.db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    b.clan_leave().unwrap();
    b.clan_leave().unwrap();
    f.result(&mut b, SocialAction::ClanLeave, SocialCode::Busy).await;
    assert!(f.clans().membership(f.ids[1]).is_some());
    lock.execute_batch("ROLLBACK").unwrap();
    f.result(&mut b, SocialAction::ClanLeave, SocialCode::Ok).await;
    assert!(f.clans().membership(f.ids[1]).is_none());
    assert_eq!(f.clans().membership(f.ids[0]).unwrap().duty, 1);
    f.world.harness.shutdown().await.unwrap();
}

/// Duty 3 may leave and dissolve alliances.
const ALLIANCE_OFFICER: &str = "
[[row]]
id=1
chief=true
sort=0
permissions=['invite','remove','appoint','notice','disband','transfer','alliance']
[[row]]
id=2
sort=100
[[row]]
id=3
sort=10
permissions=['alliance']
";

/// Holds the database's write lock while `probe` runs, so every write started meanwhile stays
/// pending; releases it after.
pub(super) async fn holding<T>(f: &OnFile, probe: impl AsyncFnOnce() -> T) -> T {
    let lock = rusqlite::Connection::open(&f.db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let value = probe().await;
    lock.execute_batch("ROLLBACK").unwrap();
    value
}

/// Ticks until character `index` is held by a pending clan write.
pub(super) async fn held(f: &OnFile, index: usize) {
    let api = f.clans();
    timeout(WATCHDOG, async {
        while !api.retained_for_test(f.ids[index]).contains(&"busy characters") {
            f.world.tick(1).await.unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the write is pending");
}

/// CSS-156: while a write is pending, a clan write that would change its clan, a clan in the
/// same alliance or one of its characters is answered `busy`: an alliance leave while the
/// leaving clan's notice is pending, and while the ally's notice is pending; a removal while
/// the removed member's rename is pending. Each pending write then completes.
#[tokio::test]
async fn css_156_writes_touching_a_pending_clan_ally_or_member_answer_busy() {
    let _timed = Timed::start("css_156_pending_touch");
    let f = OnFile::launch(
        Content::new().file("tables/clan_duties.toml", ALLIANCE_OFFICER),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1), ("Gary", 1, 1)],
        |db, ids| {
            let blue = seed_clan_with(db, &ids[..2], "Blue", |_, members| members[1].duty = 3);
            let gold = seed_clan(db, &ids[2..3], "Gold");
            link_alliance(db, blue, gold);
            seed_gm(db, "Gary", GmLevel::GameMaster);
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, _) = f.enter(2).await;
    let (mut g, _) = f.enter(3).await;
    let notice = |bot: &Bot| {
        bot.clan_notice_set(ClanNoticeSet { text: "Hold".into() })
            .unwrap();
    };
    // The leaving clan has a pending write.
    holding(&f, async || {
        notice(&a);
        held(&f, 0).await;
        b.alliance_leave().unwrap();
        f.result(&mut b, SocialAction::AllianceLeave, SocialCode::Busy)
            .await;
    })
    .await;
    f.result(&mut a, SocialAction::ClanNotice, SocialCode::Ok).await;
    // The ally has a pending write.
    holding(&f, async || {
        notice(&c);
        held(&f, 2).await;
        b.alliance_leave().unwrap();
        f.result(&mut b, SocialAction::AllianceLeave, SocialCode::Busy)
            .await;
    })
    .await;
    f.result(&mut c, SocialAction::ClanNotice, SocialCode::Ok).await;
    let blue = f.clans().membership(f.ids[0]).unwrap().clan;
    assert_eq!(f.clans().membership(f.ids[2]).unwrap().alliance, Some(blue));
    // The member to remove has a pending rename.
    holding(&f, async || {
        g.gm_command("rename Bobby Robert").unwrap();
        held(&f, 1).await;
        a.clan_remove(ClanRemove { name: "Bobby".into() }).unwrap();
        f.result(&mut a, SocialAction::ClanRemove, SocialCode::Busy).await;
    })
    .await;
    let renamed = message_ticked(&f.world, &mut g, |message| match message {
        ServerMessage::GmResult(reply) => Some(reply),
        _ => None,
    })
    .await;
    assert!(renamed.ok, "{renamed:?}");
    assert_eq!(f.clans().membership(f.ids[1]).unwrap().duty, 3);
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-061, CSS-071, CSS-156: a refunded leave that demotes the clan out of the alliance it leads
/// changes the ally too, so while the ally has a write pending the leave is answered `busy` and
/// changes nothing.
#[tokio::test]
async fn css_156_a_refunded_demotion_waits_for_the_pending_ally() {
    let _timed = Timed::start("css_156_refund_ally");
    let f = OnFile::launch(
        demotion_content(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            let blue = seed_clan(db, &ids[..2], "Blue");
            let gold = seed_clan(db, &ids[2..], "Gold");
            link_alliance(db, blue, gold);
        },
    )
    .await;
    let (_a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, _) = f.enter(2).await;
    holding(&f, async || {
        c.clan_notice_set(ClanNoticeSet { text: "Hold".into() }).unwrap();
        held(&f, 2).await;
        b.clan_leave().unwrap();
        f.result(&mut b, SocialAction::ClanLeave, SocialCode::Busy).await;
    })
    .await;
    f.result(&mut c, SocialAction::ClanNotice, SocialCode::Ok).await;
    let api = f.clans();
    let blue = api.membership(f.ids[0]).unwrap().clan;
    assert_eq!(api.membership(f.ids[1]).map(|member| member.clan), Some(blue));
    assert_eq!(api.membership(f.ids[2]).unwrap().alliance, Some(blue));
    f.world.harness.shutdown().await.unwrap();
}

/// Every later write of a war record fails.
const FAIL_WAR_WRITES: &str = "
CREATE TRIGGER fail_war_insert BEFORE INSERT ON clan_wars
BEGIN SELECT RAISE(ABORT, 'test war write failure'); END;";

/// CSS-072, CSS-076, CSS-086, CSS-143, CSS-156: a failed write answers an alliance leave, a
/// symbol upload and a war acceptance with `other` under their own action, and changes nothing.
#[tokio::test]
async fn css_156_failed_alliance_symbol_and_war_writes_answer_other() {
    let _timed = Timed::start("css_156_failed_writes_2");
    let f = OnFile::launch(
        social("[clans.symbol]\nsize=[8,8]\npixel_format='rgba8'\n"),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            let blue = seed_clan(db, &ids[..1], "Blue");
            let gold = seed_clan(db, &ids[1..2], "Gold");
            link_alliance(db, blue, gold);
            seed_clan(db, &ids[2..], "Grey");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, carol) = f.enter(2).await;
    let blue = f.clans().membership(f.ids[0]).unwrap().clan;
    f.execute(FAIL_WAR_WRITES);
    a.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::War,
        target: Some(carol.entity),
        name: None,
    })
    .unwrap();
    let challenge = message_ticked(&f.world, &mut c, |message| match message {
        ServerMessage::ClanWarChallenged(request) => Some(request.challenge),
        _ => None,
    })
    .await;
    c.clan_war_answer(ClanWarAnswer {
        challenge,
        accept: true,
    })
    .unwrap();
    f.result(&mut c, SocialAction::ClanWar, SocialCode::Other).await;
    let grey = f.clans().membership(f.ids[2]).unwrap().clan;
    assert_eq!(
        f.clans().relation(blue, grey),
        cs_server::clans::api::ClanRelation::None
    );
    f.execute(FAIL_CLAN_WRITES);
    b.alliance_leave().unwrap();
    f.result(&mut b, SocialAction::AllianceLeave, SocialCode::Other)
        .await;
    assert_eq!(f.clans().membership(f.ids[1]).unwrap().alliance, Some(blue));
    a.symbol_upload(SymbolUpload {
        width: 8,
        height: 8,
        pixels: [17, 47, 127, 128].repeat(64),
    })
    .unwrap();
    f.result(&mut a, SocialAction::SymbolUpload, SocialCode::Other)
        .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-157, CSS-041, CSS-156: deleting the only member of a clan at war disbands the clan and
/// ends the war, so the opposing clan is part of the write: while the opposing clan has a write
/// pending the deletion is refused (`not_allowed`) and changes nothing; once it is written the
/// deletion goes through.
#[tokio::test]
async fn css_157_deleting_a_clan_at_war_waits_for_the_opposing_clan() {
    let _timed = Timed::start("css_157_war_delete");
    let f = OnFile::launch(Content::new(), &[("Alice", 1, 1), ("Bobby", 1, 1)], |db, ids| {
        seed_clan(db, &ids[..1], "Blue");
        seed_clan(db, &ids[1..], "Gold");
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, bobby) = f.enter(1).await;
    a.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::War,
        target: Some(bobby.entity),
        name: None,
    })
    .unwrap();
    let challenge = message_ticked(&f.world, &mut b, |message| match message {
        ServerMessage::ClanWarChallenged(request) => Some(request.challenge),
        _ => None,
    })
    .await;
    b.clan_war_answer(ClanWarAnswer {
        challenge,
        accept: true,
    })
    .unwrap();
    message_ticked(&f.world, &mut a, |message| match message {
        ServerMessage::ClanWarState(war) if war.state == ClanWarPhase::Begun => Some(()),
        _ => None,
    })
    .await;
    a.send(ClientMessage::ReturnToCharacterSelect(
        cs_bot::proto::ReturnToCharacterSelect {},
    ))
    .unwrap();
    message_ticked(&f.world, &mut a, |message| match message {
        ServerMessage::CharacterList(_) => Some(()),
        _ => None,
    })
    .await;
    let refused = holding(&f, async || {
        b.clan_notice_set(ClanNoticeSet { text: "Hold".into() }).unwrap();
        held(&f, 1).await;
        a.delete_character(f.ids[0].0, "Alice").await.unwrap()
    })
    .await;
    assert_eq!(refused.result, DeleteCharacterReason::NotAllowed);
    f.result(&mut b, SocialAction::ClanNotice, SocialCode::Ok).await;
    assert!(f.clans().membership(f.ids[0]).is_some());
    let deleted = a.delete_character(f.ids[0].0, "Alice").await.unwrap();
    assert_eq!(deleted.result, DeleteCharacterReason::Ok);
    assert!(f.clans().membership(f.ids[0]).is_none());
    message_ticked(&f.world, &mut b, |message| match message {
        ServerMessage::ClanWarState(war) if war.state == ClanWarPhase::Ended => Some(()),
        _ => None,
    })
    .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-032, CSS-157, CSS-162: a deleted chief leaves as a chief leaving under `transfer`, and a
/// deleted chief without other members disbands its clan; each change is logged with the deleted
/// character as its actor.
#[tokio::test]
async fn css_162_a_deleted_chief_is_the_logged_actor_of_its_departure() {
    let _timed = Timed::start("css_162_deleted_actor");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::css_162_a_deleted_chief_is_the_logged_actor_of_its_departure"
    )) {
        return;
    }
    let audit = Audit::default();
    // Departures are logged as their writes complete, off the test's thread; this process runs
    // the test alone, so the subscriber may be the global one.
    tracing::subscriber::set_global_default(audit.subscriber("cs_server::clans::requests")).unwrap();
    let f = Social::launch(
        Content::new(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..2], "Blue");
            seed_clan(db, &ids[2..], "Grey");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut c, _) = f.enter(2).await;
    for (bot, index, name) in [(&mut a, 0, "Alice"), (&mut c, 2, "Carol")] {
        to_character_select(&f, bot).await;
        let deleted = bot.delete_character(f.ids[index].0, name).await.unwrap();
        assert_eq!(deleted.result, DeleteCharacterReason::Ok);
    }
    assert_eq!(f.clans().membership(f.ids[1]).unwrap().duty, 1);
    assert!(f.disbanded("Grey").await);
    let logged = audit.text();
    let line = |text: &str| {
        logged
            .lines()
            .find(|line| line.contains(text))
            .unwrap_or_else(|| panic!("no {text:?} in {logged}"))
            .to_owned()
    };
    assert!(
        line("clan chief changed on departure").contains(&format!("actor=Some({:?})", f.ids[0])),
        "{logged}"
    );
    assert!(
        line("clan disbanded").contains(&format!("actor=Some({:?})", f.ids[2])),
        "{logged}"
    );
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-070, CSS-080, specs/32 `ClanInfo`: a cloak set through the interface sends `ClanInfo`
/// with the new cloak and colour to the clan's online members and, with
/// `alliances.share_cloak`, to the members of the clans it leads in an alliance. Without it the
/// allies keep their own cloak and are sent nothing for the leader's.
#[tokio::test]
async fn css_070_080_a_cloak_change_reaches_the_clan_and_sharing_allies() {
    let _timed = Timed::start("css_080_cloak_info");
    for share in [true, false] {
        let f = Social::launch(
            social(&format!("[alliances]\nshare_cloak={share}\n")),
            &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
            |db, ids| {
                let blue = seed_clan(db, &ids[..2], "Blue");
                let gold = seed_clan(db, &ids[2..], "Gold");
                link_alliance(db, blue, gold);
            },
        )
        .await;
        let (mut a, _) = f.enter(0).await;
        let (mut b, _) = f.enter(1).await;
        let (mut c, _) = f.enter(2).await;
        let clan = |index: usize| f.clans().membership(f.ids[index]).unwrap().clan;
        f.clans().set_cloak(clan(0), 5, 0x11_2233).await.unwrap();
        if !share {
            f.clans().set_cloak(clan(2), 7, 0x44_5566).await.unwrap();
        }
        let first_info = async |bot: &mut Bot| {
            f.receive(bot, |message| match message {
                ServerMessage::ClanInfo(info) => info.clan.map(|clan| (clan.cloak, clan.cloak_colour)),
                _ => None,
            })
            .await
        };
        for bot in [&mut a, &mut b] {
            assert_eq!(first_info(bot).await, (5, 0x11_2233));
        }
        let ally = if share { (5, 0x11_2233) } else { (7, 0x44_5566) };
        assert_eq!(first_info(&mut c).await, ally, "share_cloak={share}");
        f.world.harness.shutdown().await.unwrap();
    }
}

/// CSS-032, CSS-035: `clans.transfer_to` limits the transfer candidates, not the successor of a
/// leaving chief: with no member holding a listed duty the candidates are empty, and the chief
/// who leaves still hands the clan to the member with the lowest-`sort` duty, earliest joined.
#[tokio::test]
async fn css_032_035_transfer_to_limits_candidates_not_the_leaving_chiefs_successor() {
    let _timed = Timed::start("css_035_transfer_to");
    let f = Social::launch(
        social("[clans]\ntransfer_to=[3]\n").file("tables/clan_duties.toml", ONE_DEPUTY),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    a.clan_transfer_candidates_request().unwrap();
    let names = f
        .receive(&mut a, |message| match message {
            ServerMessage::ClanTransferCandidates(list) => Some(list.names),
            _ => None,
        })
        .await;
    assert!(names.is_empty(), "{names:?}");
    a.clan_leave().unwrap();
    f.result(&mut a, SocialAction::ClanLeave, SocialCode::Ok).await;
    assert!(f.clans().membership(f.ids[0]).is_none());
    assert_eq!(f.clans().membership(f.ids[1]).unwrap().duty, 1);
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-035: `clans.transfer_interval` is the time a transfer waits after the last one; at 0 a
/// transfer may follow the last at once, in the same second.
#[tokio::test]
async fn css_035_a_zero_transfer_interval_lets_transfers_follow_at_once() {
    let _timed = Timed::start("css_035_zero_interval");
    let f = Social::launch(
        social("[clans]\ntransfer_interval=0\n"),
        &[("Alice", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, ids, "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    for _ in 0..2 {
        a.clan_transfer(ClanTransfer { name: "Bobby".into() }).unwrap();
        f.result(&mut a, SocialAction::ClanTransfer, SocialCode::Ok).await;
        b.clan_transfer(ClanTransfer { name: "Alice".into() }).unwrap();
        f.result(&mut b, SocialAction::ClanTransfer, SocialCode::Ok).await;
    }
    assert_eq!(f.clans().membership(f.ids[0]).unwrap().duty, 1);
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-075, CSS-143: a refused `ClanWarWithdraw` is answered under the kind of the challenge
/// concerned: a member who did not make the pending battle challenge is refused
/// `no_permission` under `clan_battle`; the challenger then withdraws it.
#[tokio::test]
async fn css_075_a_refused_battle_withdraw_is_answered_as_clan_battle() {
    let _timed = Timed::start("css_075_battle_withdraw");
    let f = Social::launch(
        Content::new().part("war", "[clan_battle]\nzones=[2]\nmax_seconds=60"),
        &[("Alice", 1, 1), ("Ann", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..2], "Amber");
            seed_clan(db, &ids[2..], "Birch");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut n, _) = f.enter(1).await;
    let (mut b, _) = f.enter(2).await;
    a.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::Battle,
        target: None,
        name: Some("Bobby".into()),
    })
    .unwrap();
    f.receive(&mut b, |message| match message {
        ServerMessage::ClanWarChallenged(request) => Some(request.challenge),
        _ => None,
    })
    .await;
    n.clan_war_withdraw().unwrap();
    f.result(&mut n, SocialAction::ClanBattle, SocialCode::NoPermission)
        .await;
    a.clan_war_withdraw().unwrap();
    f.receive(&mut a, |message| match message {
        ServerMessage::ClanWarState(war) if war.state == ClanWarPhase::Withdrawn => Some(()),
        _ => None,
    })
    .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-031, CSS-041: a disband drops the pending invites of the disbanded clan and no other: an
/// answer to its invite is ignored and its target may be invited again at once, while another
/// clan's pending invite still joins.
#[tokio::test]
async fn css_041_a_disband_drops_only_its_own_pending_invites() {
    let _timed = Timed::start("css_041_invites");
    let f = Social::launch(
        Content::new(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1), ("Dave", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..1], "Blue");
            seed_clan(db, &ids[1..2], "Gold");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (b, _) = f.enter(1).await;
    let (mut c, carol) = f.enter(2).await;
    let (mut d, dave) = f.enter(3).await;
    let blue = f.invite(&a, &mut c, carol.entity).await;
    let gold = f.invite(&b, &mut d, dave.entity).await;
    a.clan_disband().unwrap();
    f.result(&mut a, SocialAction::ClanDisband, SocialCode::Ok).await;
    answer(&d, gold, true);
    f.result(&mut d, SocialAction::ClanJoin, SocialCode::Ok).await;
    answer(&c, blue, true);
    let seen = f.drain(&mut c, carol.entity, 2).await;
    assert!(
        !seen
            .iter()
            .any(|message| matches!(message, ServerMessage::SocialResult(_))),
        "{seen:?}"
    );
    f.invite(&b, &mut c, carol.entity).await;
    assert!(f.clans().membership(f.ids[2]).is_none());
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-031, CSS-156: an acceptance from a character with a write pending (its own clan
/// creation) fails the re-check `busy`: the answerer gets `clan_join` and the inviter
/// `clan_invite` with the code and the target's name, and the invitation ends.
#[tokio::test]
async fn css_031_an_acceptance_while_pending_ends_the_invite_busy_for_both() {
    let _timed = Timed::start("css_031_pending_answer");
    let f = OnFile::launch(Content::new(), &[("Alice", 1, 1), ("Carol", 1, 1)], |db, ids| {
        seed_clan(db, &ids[..1], "Blue");
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut c, carol) = f.enter(1).await;
    a.clan_invite(cs_bot::proto::ClanInvite { target: carol.entity })
        .unwrap();
    let invite = message_ticked(&f.world, &mut c, |message| match message {
        ServerMessage::ClanInvited(invite) => Some(invite.invite),
        _ => None,
    })
    .await;
    holding(&f, async || {
        clan_create(&c, "Green");
        held(&f, 1).await;
        answer(&c, invite, true);
        f.result(&mut c, SocialAction::ClanJoin, SocialCode::Busy).await;
        let busy = message_ticked(&f.world, &mut a, |message| match message {
            ServerMessage::SocialResult(result) if result.action == SocialAction::ClanInvite => Some(result),
            _ => None,
        })
        .await;
        assert_eq!(
            (busy.code, busy.name.as_deref()),
            (SocialCode::Busy, Some("Carol"))
        );
    })
    .await;
    f.result(&mut c, SocialAction::ClanCreate, SocialCode::Ok).await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-075, CSS-143: a refused `ClanWarSurrender` during a battle is answered `clan_battle`: a
/// member without `clan_war` is refused `no_permission`.
#[tokio::test]
async fn css_075_a_refused_battle_surrender_is_answered_as_clan_battle() {
    let _timed = Timed::start("css_075_battle_surrender");
    let f = Social::launch(
        Content::new().part("war", "[clan_battle]\nzones=[2]\nmax_seconds=60"),
        &[("Alice", 1, 1), ("Ann", 1, 1), ("Bobby", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..2], "Amber");
            seed_clan(db, &ids[2..], "Birch");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut n, _) = f.enter(1).await;
    let (mut b, _) = f.enter(2).await;
    a.clan_war_declare(ClanWarDeclare {
        kind: ClanWarKind::Battle,
        target: None,
        name: Some("Bobby".into()),
    })
    .unwrap();
    let challenge = f
        .receive(&mut b, |message| match message {
            ServerMessage::ClanWarChallenged(request) => Some(request.challenge),
            _ => None,
        })
        .await;
    b.clan_war_answer(ClanWarAnswer {
        challenge,
        accept: true,
    })
    .unwrap();
    // Both sides go to the battle zone and stand there.
    for bot in [&mut a, &mut n, &mut b] {
        let ServerMessage::ZoneChange(change) =
            ticking(&f, bot, |message| matches!(message, ServerMessage::ZoneChange(_))).await
        else {
            unreachable!()
        };
        bot.zone_ready(change.zone).await.unwrap();
    }
    n.clan_war_surrender().unwrap();
    ticking(&f, &mut n, |message| {
        matches!(message, ServerMessage::SocialResult(result)
            if result.action == SocialAction::ClanBattle && result.code == SocialCode::NoPermission)
    })
    .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-156: while a member's write is pending it is still answered its member list, and a
/// write of its own is `busy`; the pending write then completes.
#[tokio::test]
async fn css_156_a_member_with_a_pending_write_still_gets_its_list() {
    let _timed = Timed::start("css_156_pending_list");
    let f = OnFile::launch(Content::new(), &[("Alice", 1, 1), ("Bobby", 1, 1)], |db, ids| {
        seed_clan(db, ids, "Blue");
    })
    .await;
    let (mut a, _) = f.enter(0).await;
    holding(&f, async || {
        a.clan_notice_set(ClanNoticeSet { text: "Held".into() }).unwrap();
        held(&f, 0).await;
        a.clan_members_request().unwrap();
        let list = message_ticked(&f.world, &mut a, |message| match message {
            ServerMessage::ClanMembers(list) => Some(list),
            _ => None,
        })
        .await;
        assert_eq!(list.members.len(), 2);
        a.clan_disband().unwrap();
        f.result(&mut a, SocialAction::ClanDisband, SocialCode::Busy)
            .await;
    })
    .await;
    f.result(&mut a, SocialAction::ClanNotice, SocialCode::Ok).await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-022, CSS-156: a creation is `busy` while a creation of the same name is pending; the
/// first then creates the clan and the name is taken.
#[tokio::test]
async fn css_022_156_a_name_being_created_is_busy() {
    let _timed = Timed::start("css_022_name_pending");
    let f = OnFile::launch(Content::new(), &[("Alice", 1, 1), ("Bobby", 1, 1)], |_, _| {}).await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    holding(&f, async || {
        clan_create(&a, "Green");
        held(&f, 0).await;
        clan_create(&b, "Green");
        f.result(&mut b, SocialAction::ClanCreate, SocialCode::Busy).await;
    })
    .await;
    f.result(&mut a, SocialAction::ClanCreate, SocialCode::Ok).await;
    clan_create(&b, "Green");
    f.result(&mut b, SocialAction::ClanCreate, SocialCode::NameTaken)
        .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-022, CSS-023: the name check is one of the creation's checks, made before its storage
/// transaction: a creation naming an existing clan (case folded), or a disbanded clan's name
/// while `clans.name_hold_days` holds it, is answered `name_taken` at once while storage is held
/// by another writer.
#[tokio::test]
async fn css_022_a_taken_or_held_name_is_refused_before_any_write() {
    let _timed = Timed::start("css_022_taken_before_write");
    let f = OnFile::launch(
        Content::new(),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..1], "Blue");
            seed_clan(db, &ids[2..], "Gold");
        },
    )
    .await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, _) = f.enter(2).await;
    c.clan_disband().unwrap();
    f.result(&mut c, SocialAction::ClanDisband, SocialCode::Ok).await;
    holding(&f, async || {
        for name in ["BLUE", "Gold"] {
            clan_create(&b, name);
            f.result(&mut b, SocialAction::ClanCreate, SocialCode::NameTaken)
                .await;
        }
    })
    .await;
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-022, CSS-156: a creation that costs money is `busy` while the creator's inventory has a
/// write pending (here a letter it sends); a free creation is not held by it.
#[tokio::test]
async fn css_022_156_a_paid_creation_waits_for_the_inventory() {
    let _timed = Timed::start("css_022_paid_busy");
    for cost in [10, 0] {
        let f = OnFile::launch(
            social(&format!("[clans]\ncreate_cost={cost}\n")),
            &[("Alice", 1, 1), ("Bobby", 1, 1)],
            |db, ids| {
                seed_state(db, ids[0], |state| state.money = 100);
            },
        )
        .await;
        let (mut a, _) = f.enter(0).await;
        holding(&f, async || {
            a.mail_send(cs_bot::proto::MailSend {
                to: "Bobby".into(),
                subject: "Hello".into(),
                text: String::new(),
                money: 0,
                item: None,
                postage: 0,
            })
            .unwrap();
            // The letter looks its receiver up off the zone before its write is queued; nothing
            // shows when it is, so the creation follows half a second of ticks later.
            for _ in 0..50 {
                f.world.tick(1).await.unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            clan_create(&a, "Green");
            if cost > 0 {
                f.result(&mut a, SocialAction::ClanCreate, SocialCode::Busy).await;
            }
        })
        .await;
        f.result(&mut a, SocialAction::MailSend, SocialCode::Ok).await;
        if cost == 0 {
            f.result(&mut a, SocialAction::ClanCreate, SocialCode::Ok).await;
        }
        f.world.harness.shutdown().await.unwrap();
    }
}

/// CSS-030: the target of an invite is a player in the requester's interest area, the requester
/// included: an invite to oneself is found and refused `self`, and one to an online player
/// outside the interest area is `not_found`.
#[tokio::test]
async fn css_030_an_invite_finds_its_target_in_the_interest_area() {
    let _timed = Timed::start("css_030_invite_area");
    let f = Social::launch(Content::new(), &[("Alice", 1, 1), ("Carol", 1, 2)], |db, ids| {
        seed_clan(db, &ids[..1], "Blue");
    })
    .await;
    let (mut a, alice) = f.enter(0).await;
    let (_c, carol) = f.enter(1).await;
    for (target, code) in [
        (alice.entity, SocialCode::SelfTarget),
        (carol.entity, SocialCode::NotFound),
    ] {
        a.clan_invite(cs_bot::proto::ClanInvite { target }).unwrap();
        f.result(&mut a, SocialAction::ClanInvite, code).await;
    }
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-030, CSS-156: an invite to a target with a pending invite is `busy`, and so is one to a
/// target with a clan write pending (its own creation); the creation then completes.
#[tokio::test]
async fn css_030_156_an_invite_to_a_reserved_or_pending_target_is_busy() {
    let _timed = Timed::start("css_030_invite_busy");
    let f = OnFile::launch(
        Content::new(),
        &[("Alice", 1, 1), ("Carol", 1, 1), ("Dave", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..1], "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut c, carol) = f.enter(1).await;
    let (mut d, dave) = f.enter(2).await;
    let invite = |target| cs_bot::proto::ClanInvite { target };
    a.clan_invite(invite(carol.entity)).unwrap();
    message_ticked(&f.world, &mut c, |message| match message {
        ServerMessage::ClanInvited(invite) => Some(invite.invite),
        _ => None,
    })
    .await;
    a.clan_invite(invite(carol.entity)).unwrap();
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::Busy).await;
    holding(&f, async || {
        clan_create(&d, "Green");
        held(&f, 2).await;
        a.clan_invite(invite(dave.entity)).unwrap();
        f.result(&mut a, SocialAction::ClanInvite, SocialCode::Busy).await;
    })
    .await;
    f.result(&mut d, SocialAction::ClanCreate, SocialCode::Ok).await;
    f.world.harness.shutdown().await.unwrap();
}

/// Duties where the join duty (2) holds at most one member.
const ONE_JOINER: &str = "
[[row]]
id=1
chief=true
sort=0
permissions=['invite','remove','appoint','notice','disband','transfer']
[[row]]
id=2
sort=100
max=1
";

/// CSS-010, CSS-030: the join duty's `max` counts pending invites: with room for one joining
/// member an invite is sent, and a second invite while the first is pending, or once its target
/// has joined, is refused `clan_full`.
#[tokio::test]
async fn css_010_030_the_join_duty_max_counts_pending_invites() {
    let _timed = Timed::start("css_030_join_max");
    let f = Social::launch(
        Content::new().file("tables/clan_duties.toml", ONE_JOINER),
        &[("Alice", 1, 1), ("Carol", 1, 1), ("Dave", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[..1], "Blue");
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut c, carol) = f.enter(1).await;
    let (_d, dave) = f.enter(2).await;
    let invite = f.invite(&a, &mut c, carol.entity).await;
    a.clan_invite(cs_bot::proto::ClanInvite { target: dave.entity })
        .unwrap();
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::ClanFull)
        .await;
    answer(&c, invite, true);
    f.result(&mut c, SocialAction::ClanJoin, SocialCode::Ok).await;
    assert_eq!(f.clans().membership(f.ids[1]).unwrap().duty, 2);
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::Ok).await;
    a.clan_invite(cs_bot::proto::ClanInvite { target: dave.entity })
        .unwrap();
    f.result(&mut a, SocialAction::ClanInvite, SocialCode::ClanFull)
        .await;
    f.world.harness.shutdown().await.unwrap();
}

/// Duties where an appointable officer (3) may invite and a member (2) may not.
const INVITE_OFFICER: &str = "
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
permissions=['invite']
";

/// CSS-030, CSS-031: an acceptance re-checks the inviter's invite permission before where the
/// inviter is: an officer who invited, lost the duty and left for another zone makes it fail
/// `no_permission`, the target answered under `clan_join` and the inviter under `clan_invite`
/// with the target's name.
#[tokio::test]
async fn css_031_an_acceptance_after_the_inviter_lost_its_permission_fails() {
    let _timed = Timed::start("css_031_lost_permission");
    let f = Social::launch(
        Content::new().file("tables/clan_duties.toml", INVITE_OFFICER),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan_with(db, &ids[..2], "Blue", |_, members| members[1].duty = 3);
            seed_gm(db, "Bobby", GmLevel::GameMaster);
        },
    )
    .await;
    let (mut a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, carol) = f.enter(2).await;
    let invite = f.invite(&b, &mut c, carol.entity).await;
    a.clan_set_duty(ClanSetDuty {
        name: "Bobby".into(),
        duty: 2,
    })
    .unwrap();
    f.result(&mut a, SocialAction::ClanDuty, SocialCode::Ok).await;
    b.gm_command("zone 2").unwrap();
    let zone = f
        .receive(&mut b, |message| match message {
            ServerMessage::ZoneChange(change) => Some(change.zone),
            _ => None,
        })
        .await;
    b.zone_ready(zone).await.unwrap();
    answer(&c, invite, true);
    f.result(&mut c, SocialAction::ClanJoin, SocialCode::NoPermission)
        .await;
    let refused = f
        .result(&mut b, SocialAction::ClanInvite, SocialCode::NoPermission)
        .await;
    assert_eq!(refused.name.as_deref(), Some("Carol"));
    assert!(f.clans().membership(f.ids[2]).is_none());
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-030, CSS-031: an acceptance re-checks that the inviter is still in the target's interest
/// area: an inviter who moved out of it within the zone makes it fail `not_found` for both.
#[tokio::test]
async fn css_031_an_acceptance_after_the_inviter_moved_away_is_not_found() {
    let _timed = Timed::start("css_031_moved_away");
    let f = Social::launch(
        // Interest regions of 8 m, one region around: (30, 4) is out of (4, 4)'s area.
        Content::new()
            .file("tables/clan_duties.toml", INVITE_OFFICER)
            .part("interest", "region_size=8.0\nradius=1\n"),
        &[("Alice", 1, 1), ("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan_with(db, &ids[..2], "Blue", |_, members| members[1].duty = 3);
            seed_gm(db, "Bobby", GmLevel::GameMaster);
        },
    )
    .await;
    let (_a, _) = f.enter(0).await;
    let (mut b, _) = f.enter(1).await;
    let (mut c, carol) = f.enter(2).await;
    let invite = f.invite(&b, &mut c, carol.entity).await;
    b.gm_command("goto 1 30 4").unwrap();
    f.receive(&mut b, |message| match message {
        ServerMessage::EntityDespawn(gone) if gone.id == carol.entity => Some(()),
        _ => None,
    })
    .await;
    answer(&c, invite, true);
    f.result(&mut c, SocialAction::ClanJoin, SocialCode::NotFound)
        .await;
    f.result(&mut b, SocialAction::ClanInvite, SocialCode::NotFound)
        .await;
    assert!(f.clans().membership(f.ids[2]).is_none());
    f.world.harness.shutdown().await.unwrap();
}

/// CSS-020, CSS-022: with `clans.name_hold_days` 0 a disbanded clan's name is not held: another
/// creation may take it at once.
#[tokio::test]
async fn css_020_a_zero_name_hold_frees_the_name_at_once() {
    let _timed = Timed::start("css_020_zero_hold");
    let f = Social::launch(
        social("[clans]\nname_hold_days=0\n"),
        &[("Bobby", 1, 1), ("Carol", 1, 1)],
        |db, ids| {
            seed_clan(db, &ids[1..], "Gold");
        },
    )
    .await;
    let (mut b, _) = f.enter(0).await;
    let (mut c, _) = f.enter(1).await;
    c.clan_disband().unwrap();
    f.result(&mut c, SocialAction::ClanDisband, SocialCode::Ok).await;
    clan_create(&b, "Gold");
    f.result(&mut b, SocialAction::ClanCreate, SocialCode::Ok).await;
    f.world.harness.shutdown().await.unwrap();
}
