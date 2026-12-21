//! Event runs (specs/48 NQS-014, NQS-023 – NQS-026) at the edges the other event tests leave
//! open: what a committed run sends, the order of its messages, and the triggers that start one.

use cs_bot::proto::{QuestAction, QuestCode, SkillPointsReason};

use super::gm_commands::Audit;
use super::npc_events::{Talk, dialogue_response, talk_content};
use super::quests::{request, result as quest_result};
use super::*;

const CLASSES: &str = "[[row]]\nid=1\nname='test.quest'\n[[row]]\nid=2\nname='test.quest'";
const LEVELS: &str = "[[row]]\nlevel=1\nexperience=50\n[[row]]\nlevel=2\nexperience=1000";

/// The reasons of the `SkillPoints` among `messages`.
fn skill_point_reasons(messages: &[ServerMessage]) -> Vec<SkillPointsReason> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::SkillPoints(points) => Some(points.reason),
            _ => None,
        })
        .collect()
}

/// NQS-022 (`class_change`, `give_experience`), NQS-024: a committed run that changes the class
/// sends `SkillPoints { reason: class }`; one that gains a level sends `SkillPoints { reason:
/// level }`.
#[tokio::test]
async fn nqs_024_a_run_sends_skill_points_with_the_class_or_level_reason() {
    let _timed = Timed::start("nqs_024_skill_points");
    let events = "
[[event]]
id=50
do=[{op='class_change',to=2}]
[[event]]
id=51
do=[{op='give_experience',amount=60}]
";
    let content = talk_content(events, "return {}", "", "")
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    let (result, before) = talk.gm("event 50").await;
    assert_eq!(result.text, "event completed", "{result:?}");
    assert_eq!(skill_point_reasons(&before), [SkillPointsReason::Class]);
    let (result, before) = talk.gm("event 51").await;
    assert_eq!(result.text, "event completed", "{result:?}");
    assert_eq!(skill_point_reasons(&before), [SkillPointsReason::Level]);
    let state = talk.stored().await;
    assert_eq!(state.level, 2);
    talk.end().await;
}

/// NQS-023: a run past a bound stops and logs the event, the character and the bound. The event is
/// the run's own (the one its trigger started); a quest request's run has none, so its line names
/// no event.
#[tokio::test]
async fn nqs_023_a_run_past_its_bound_logs_the_event_character_and_bound() {
    use tracing::instrument::WithSubscriber as _;

    let _timed = Timed::start("nqs_023_bound_log");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::nqs_023_a_run_past_its_bound_logs_the_event_character_and_bound"
    )) {
        return;
    }
    let audit = Audit::default();
    let events = "
[[event]]
id=1
do=[{op='give_money',amount=1}]
[[event]]
id=3
do=[{op='say',text='test.answer'}]
[[event]]
id=52
do=[{op='run',event=52}]
[[event]]
id=53
do=[{op='run',event=53}]
";
    let content = talk_content(events, "return {}", "", "")
        .file("tables/quests.toml", "[[row]]\nid=90\ntitle='test.quest'")
        .file(
            "tables/quest_steps.toml",
            "[[row]]\nquest=90\nstep=1\nvariant=0\nkills=[{templates=[18],count=1}]",
        )
        .file("tables/quest_scripts.toml", "[[row]]\nquest=90\nstart_event=53");
    let world = Talk::world(content)
        .with_subscriber(audit.subscriber("cs_server::zone::events"))
        .await;
    let sage = world
        .player(Seed::new("StorySage").at(4.0, 4.0).gm(GmLevel::GameMaster))
        .await;
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    let (result, _) = talk.gm("event 52").await;
    assert_eq!(result.text, "event reached its depth limit", "{result:?}");
    request(&talk.bot, 1, 90, QuestAction::Start, None, None);
    quest_result(&mut talk.bot, Some(1), QuestCode::Ok).await;
    let lines = audit.lines("event run reached limit");
    assert_eq!(lines.len(), 2, "{}", audit.text());
    let character = format!("character={}", sage.0);
    assert!(
        lines[0].contains(&character) && lines[0].contains("event=52") && lines[0].contains("bound=Depth"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains(&character) && !lines[1].contains("event=") && lines[1].contains("bound=Depth"),
        "{lines:?}"
    );
    // NQS-022: a talk whose run shows nothing is logged with its NPC and event; one that shows a
    // dialogue is not.
    talk.talk(1);
    talk.talk(10);
    talk.receive(|message: &ServerMessage| matches!(message, ServerMessage::NpcDialog(_)).then_some(()))
        .await;
    let lines = audit.lines("npc talk event showed no dialogue or window");
    assert_eq!(lines.len(), 1, "{}", audit.text());
    assert!(lines[0].contains("event=1 "), "{lines:?}");
    talk.end().await;
}

/// NQS-024, NQS-012: a run's messages are sent after its commit; a character that died while the
/// commit was being written gets the run's own notice (Q-2081), but neither its dialogue nor the
/// windows it opens (here `class_change` without an NPC, Q-1527, and the `preview` window sent as
/// `FeatureOpen`): death closes them. WLD-094: nor does
/// the run's level refill bring its hp back.
#[tokio::test]
async fn nqs_024_a_character_dead_before_the_commit_gets_no_dialogue_from_the_run() {
    let _timed = Timed::start("nqs_024_dead_commit");
    let events = "
[[event]]
id=54
do=[
  {op='say',text='test.answer'},
  {op='open',window='class_change',arg=0},
  {op='open',window='preview',arg=1},
  {op='notice',kind='system',text='test.done',to='self'},
  {op='give_money',amount=1},
  {op='give_experience',amount=60},
]
";
    let content = talk_content(events, "return {}", "", "")
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    talk.world.zone(CombatTestCommand::HoldEventWrites(true)).await;
    talk.bot.gm_command("event 54").unwrap();
    let server = talk.world.server();
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, talk.character, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the event write did not become pending");
    talk.world.zone(CombatTestCommand::Kill(talk.id)).await;
    talk.world.zone(CombatTestCommand::HoldEventWrites(false)).await;
    let seen = until(&mut talk.bot, |message| {
        matches!(message, ServerMessage::GmResult(_))
    })
    .await;
    assert!(
        seen.iter().any(|message| matches!(message,
            ServerMessage::Notice(notice) if notice.text.as_deref() == Some("test.done"))),
        "{seen:?}"
    );
    assert!(!seen.iter().any(dialogue_response), "{seen:?}");
    assert!(
        !seen.iter().any(|message| matches!(
            message,
            ServerMessage::ClassChangeOffer(_) | ServerMessage::FeatureOpen(_)
        )),
        "{seen:?}"
    );
    assert_eq!(talk.stored().await.money, 1);
    // The run's level refill reached its commit but not the dead character: leaving stores hp 0.
    talk.bot
        .send(cs_bot::proto::ClientMessage::Logout(cs_bot::proto::Logout {}))
        .unwrap();
    talk.world.released("StorySage").await;
    let saved = talk.stored().await;
    assert_eq!((saved.level, saved.hp), (2, 0));
    talk.end().await;
}

/// NQS-024, NQS-014 (Q-2081): a run that starts while the character is dead (a GM `event`) sends it
/// its own notice as for the living, whether the run changes nothing durable (60) or commits (61);
/// its dialogue and the windows it opens (`class_change` without an NPC, the `preview` window, an
/// item showcase) are withheld.
#[tokio::test]
async fn nqs_024_a_run_started_while_dead_sends_its_notice_but_no_dialogue_or_window() {
    let _timed = Timed::start("nqs_024_dead_start");
    let shown = "{op='say',text='test.answer'},\n\
                 {op='open',window='class_change',arg=0},\n\
                 {op='open',window='preview',arg=1},\n\
                 {op='showcase',item=501},\n\
                 {op='notice',kind='system',text='test.done',to='self'},";
    let events = format!(
        "[[event]]\nid=60\ndo=[\n{shown}\n]\n\
         [[event]]\nid=61\ndo=[\n{shown}\n{{op='give_money',amount=1}},\n]\n"
    );
    let content = talk_content(&events, "return {}", "", "").file("tables/classes.toml", CLASSES);
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    let (killed, _) = talk.gm("kill StorySage").await;
    assert!(killed.ok, "{killed:?}");
    for event in [60, 61] {
        // The run's messages are all sent before its GM reply.
        let (result, seen) = talk.gm(&format!("event {event}")).await;
        assert_eq!(result.text, "event completed", "event {event}: {result:?}");
        assert!(
            seen.iter().any(|message| matches!(message,
                ServerMessage::Notice(notice) if notice.text.as_deref() == Some("test.done"))),
            "event {event}: {seen:?}"
        );
        // The committing run's update reaches the dead character too.
        assert_eq!(
            seen.iter().any(|message| matches!(message,
                ServerMessage::InventoryUpdate(update) if update.money == Some(1))),
            event == 61,
            "event {event}: {seen:?}"
        );
        assert!(
            !seen.iter().any(|message| dialogue_response(message)
                || matches!(
                    message,
                    ServerMessage::ClassChangeOffer(_)
                        | ServerMessage::FeatureOpen(_)
                        | ServerMessage::ItemShowcase(_)
                )),
            "event {event}: {seen:?}"
        );
    }
    assert_eq!(talk.stored().await.money, 1);
    talk.end().await;
}

/// The quests of the dialogues among `messages`.
fn offered(messages: &[ServerMessage]) -> Vec<u32> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::NpcDialog(dialogue) => dialogue.quest.as_ref().map(|quest| quest.quest),
            _ => None,
        })
        .collect()
}

/// NQS-051: an experience gain makes an automatic offer only with `quests.offer_on_experience`, and
/// with it a run that gains no experience makes none.
#[tokio::test]
async fn nqs_051_experience_offers_follow_offer_on_experience() {
    let _timed = Timed::start("nqs_051_experience");
    let events = "
[[event]]
id=55
do=[{op='give_experience',amount=10}]
[[event]]
id=56
do=[{op='give_money',amount=1}]
";
    let quests = "[[row]]\nid=91\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=2\n\
                  [[row]]\nid=92\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=1";
    let steps = "[[row]]\nquest=91\nstep=1\nvariant=0\n[[row]]\nquest=92\nstep=1\nvariant=0";
    for setting in [false, true] {
        let content = talk_content(
            events,
            "return {}",
            &format!("[quests]\noffer_on_experience={setting}"),
            "",
        )
        .file("tables/quests.toml", quests)
        .file("tables/quest_steps.toml", steps)
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
        let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
        // The login's one offer (taken before `Talk` settles), then nothing until a trigger.
        let (result, before) = talk.gm("event 56").await;
        assert_eq!(result.text, "event completed", "{result:?}");
        let mut seen = before;
        seen.extend(zone_barrier(&mut talk.bot, talk.id).await);
        assert_eq!(
            offered(&seen),
            [0u32; 0],
            "no experience, setting {setting}: {seen:?}"
        );
        let (result, before) = talk.gm("event 55").await;
        assert_eq!(result.text, "event completed", "{result:?}");
        let mut seen = before;
        seen.extend(zone_barrier(&mut talk.bot, talk.id).await);
        let expected: &[u32] = if setting { &[92] } else { &[] };
        assert_eq!(
            offered(&seen),
            expected,
            "experience, setting {setting}: {seen:?}"
        );
        assert_eq!(talk.stored().await.level, 1);
        talk.end().await;
    }
}

/// NQS-014 (Q-2078): a trigger refused before its run starts uses none of `dialogue.max_runs`: a
/// dead character's `Interact` (NQS-002) and `NpcAnswer` (NQS-007) start nothing. A run that
/// starts counts, the character dead or not: two GM `event` runs while dead use the whole budget
/// of 2, so a third in the same second is dropped, and after the respawn too, until the next second.
#[tokio::test]
async fn nqs_014_runs_that_start_while_dead_count_toward_the_run_budget() {
    let _timed = Timed::start("nqs_014_dead");
    let events = "[[event]]\nid=1\ndo=[{op='give_money',amount=100}]\n\
                  [[event]]\nid=56\ndo=[{op='menu',style='popup',text='test.popup',choices=[{label='test.pick',event=1}]}]\n\
                  [[event]]\nid=57\ndo=[{op='give_money',amount=1}]";
    let content = talk_content(events, "return {}", "[dialogue]\nmax_runs=2", "");
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    // A popup tied to no NPC: death leaves its token live (NQS-007).
    talk.bot.gm_command("event 56").unwrap();
    let token = talk.dialogue().await.token;
    let (killed, _) = talk.gm("kill StorySage").await;
    assert!(killed.ok, "{killed:?}");
    talk.second().await;
    for _ in 0..3 {
        talk.talk(1);
        talk.answer(token, 0);
    }
    // TargetHp is not answered for the dead, so the zone's StatReset reply is the barrier.
    talk.bot
        .stat_reset(cs_bot::proto::StatReset {
            npc: talk.npcs[&4],
            query: true,
            price: 0,
        })
        .unwrap();
    talk.receive(|message| {
        assert!(
            !dialogue_response(message),
            "a dead character's refused trigger was answered: {message:?}"
        );
        matches!(message, ServerMessage::StatResetResult(_)).then_some(())
    })
    .await;
    for _ in 0..2 {
        let (result, _) = talk.gm("event 57").await;
        assert_eq!(result.text, "event completed", "{result:?}");
    }
    let (result, _) = talk.gm("event 57").await;
    assert_eq!(
        (result.ok, result.text.as_str()),
        (false, "event run limit reached"),
        "{result:?}"
    );
    talk.bot.respawn_request().unwrap();
    talk.receive(|message| matches!(message, ServerMessage::Respawn(_)).then_some(()))
        .await;
    let (result, _) = talk.gm("event 57").await;
    assert_eq!(result.text, "event run limit reached", "{result:?}");
    assert_eq!(talk.stored().await.money, 2);
    talk.second().await;
    let (result, _) = talk.gm("event 57").await;
    assert_eq!(result.text, "event completed", "{result:?}");
    assert_eq!(talk.stored().await.money, 3);
    talk.end().await;
}

/// NQS-026: a `leave` area event runs only when an accepted move goes from inside the area to
/// outside it: not on a move outside it that never entered, nor on a move inside it, even when
/// its event has no condition of its own.
#[tokio::test]
async fn nqs_026_a_leave_event_runs_only_on_leaving_the_area() {
    use cs_bot::proto::{MoveInput, MoveMode};
    use cs_formats::zone::{Area, AreaAction, AreaShape};

    let _timed = Timed::start("nqs_026_leave");
    let events = "[[event]]\nid=58\ndo=[{op='set_var',name='left',add=1},{op='say',text='test.third'}]\n\
                  [[event]]\nid=59";
    let content = talk_content(
        events,
        "return {}",
        "",
        "[[area_event]]\ncode=7\nevent=58\non='leave'\n",
    )
    .areas(vec![Area {
        code: 7,
        shape: AreaShape::Circle {
            center: [6.0, 4.0],
            radius: 0.75,
        },
        action: AreaAction::None,
        colour: 0,
        timing: [0.0; 3],
        keep_effect: false,
        text: String::new(),
    }]);
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    // From (4, 4): outside to outside, in, inside it, out.
    for (seq, x, said) in [
        (1, 4.5, None),
        (2, 6.0, None),
        (3, 6.25, None),
        (4, 4.0, Some("test.third")),
    ] {
        talk.second().await;
        talk.second().await;
        talk.world.advance(Duration::from_secs(2)).await.unwrap();
        talk.bot
            .move_input(MoveInput {
                seq,
                tick: u32::MAX,
                position: [x, 0.0, 4.0],
                heading: 0.0,
                mode: MoveMode::Walk,
                speed: None,
            })
            .unwrap();
        session_barrier(&mut talk.bot).await;
        talk.world.tick(1).await.unwrap();
        // A run the move started commits before the GM run, which queues behind it.
        let (_, seen) = talk.gm("event 59").await;
        assert!(
            !seen
                .iter()
                .any(|message| matches!(message, ServerMessage::MoveCorrection(_))),
            "{seen:?}"
        );
        let dialogues: Vec<_> = seen
            .iter()
            .filter_map(|message| match message {
                ServerMessage::NpcDialog(dialogue) => Some(dialogue.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(dialogues, said.into_iter().collect::<Vec<_>>(), "move {seq}");
    }
    assert_eq!(talk.stored().await.events.vars.get("left"), Some(&1));
    talk.end().await;
}

/// NQS-045, NQS-024, NQS-121: kill credit that arrives while the character's run commit is still being
/// written waits behind the run (runs are serialised); a logout in that time carries the waiting
/// credit to the stored record instead of dropping it, while a talk run waiting there is dropped
/// (leaving closes the character's NPC session).
#[tokio::test]
async fn nqs_045_121_kill_credit_waiting_behind_a_commit_survives_a_logout() {
    let _timed = Timed::start("nqs_045_waiting_credit");
    // NPC 1's talk event (a talk, not a GM command, whose reply would hold the session), and
    // NPC 10's.
    let events = "[[event]]\nid=1\ndo=[{op='give_money',amount=1}]\n\
                  [[event]]\nid=3\ndo=[{op='set_var',name='late',value=1}]";
    let content = talk_content(events, "return {}", "", "")
        .file("tables/quests.toml", "[[row]]\nid=93\ntitle='test.quest'")
        .file(
            "tables/quest_steps.toml",
            "[[row]]\nquest=93\nstep=1\nvariant=0\nkills=[{templates=[18],count=2}]",
        );
    let world = Talk::world(content).await;
    let account = world.account("StorySage", GmLevel::GameMaster).await;
    let id = world
        .character(account, Seed::new("StorySage").at(4.0, 4.0))
        .await;
    let mut state = world.saved(id).await;
    state.events.quests.insert(
        93,
        cs_storage::QuestRecord {
            status: cs_storage::QuestStatus::Active,
            step: 1,
            variant: 0,
            counters: [0; 4],
            completions: 0,
            started_at: None,
            completed_at: None,
        },
    );
    world
        .storage()
        .save_character_state(id, state)
        .unwrap()
        .await
        .unwrap();
    let mut talk = Talk::enter(world, "StorySage", id).await;
    let monster = talk.npcs[&18];
    talk.world
        .zone(CombatTestCommand::Strike {
            attacker: talk.id,
            target: monster,
        })
        .await;
    talk.bot
        .send(cs_bot::proto::ClientMessage::Target(cs_bot::proto::Target {
            target: Some(monster),
        }))
        .unwrap();
    let server = talk.world.server();
    let state =
        async |server: &cs_server::server::Server| server.test_item_transfers(WORLD, 1, id, None).await;
    talk.world.zone(CombatTestCommand::HoldEventWrites(true)).await;
    talk.talk(1);
    timeout(WATCHDOG, async {
        while state(server).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the event write did not become pending");
    // NPC 10's talk run and the kill's credit queue behind the held run.
    talk.talk(10);
    gm(&mut talk.bot, "kill").await;
    talk.bot
        .send(cs_bot::proto::ClientMessage::Logout(cs_bot::proto::Logout {}))
        .unwrap();
    timeout(WATCHDOG, async {
        while state(server).await != Some((true, true)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the logout did not freeze the character");
    talk.world.zone(CombatTestCommand::HoldEventWrites(false)).await;
    talk.world.released("StorySage").await;
    talk.world.storage().list_accounts().unwrap().await.unwrap();
    let saved = talk.world.saved(id).await;
    assert_eq!(saved.money, 1);
    assert_eq!(saved.events.quests[&93].counters, [1, 0, 0, 0]);
    assert!(!saved.events.vars.contains_key("late"), "{:?}", saved.events.vars);
    talk.world.end().await;
}

/// NQS-022, NQS-023: an event's `else` and an action's `on_fail` event nest one level deeper, as
/// `run` does, so a chain of either that names its own event stops at `events.max_depth`, long
/// before `events.max_steps`.
#[tokio::test]
async fn nqs_022_023_else_and_on_fail_chains_stop_at_the_depth_limit() {
    let _timed = Timed::start("nqs_023_chain_depth");
    let events = "
[[event]]
id=61
when=[{op='never'}]
else=61
[[event]]
id=62
do=[{op='take_item',item=501,on_fail=62}]
";
    let mut talk = Talk::start_as(talk_content(events, "return {}", "", ""), GmLevel::GameMaster).await;
    for line in ["event 61", "event 62"] {
        let (result, _) = talk.gm(line).await;
        assert_eq!(result.text, "event reached its depth limit", "{line}: {result:?}");
    }
    talk.end().await;
}

/// NQS-024, NQS-026: runs of one character are serialised in the order they were triggered: a
/// level-up run triggered by a commit that finishes while a talk run waits behind it runs after
/// that talk run, not before it.
#[tokio::test]
async fn nqs_024_a_run_triggered_at_a_commit_waits_behind_the_queued_runs() {
    let _timed = Timed::start("nqs_024_order");
    let events = "
[[event]]
id=1
do=[{op='give_experience',amount=60}]
[[event]]
id=3
do=[{op='notice',kind='system',text='test.second',to='self'}]
[[event]]
id=4
do=[{op='notice',kind='system',text='test.third',to='self'}]
";
    let content = talk_content(events, "return {}", "[events]\non_level=4", "")
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
    let mut talk = Talk::start(content).await;
    let server = talk.world.server();
    talk.world.zone(CombatTestCommand::HoldEventWrites(true)).await;
    talk.talk(1);
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, talk.character, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the event write did not become pending");
    // NPC 10's talk runs event 3; it waits behind the held run.
    talk.talk(10);
    zone_barrier(&mut talk.bot, talk.id).await;
    talk.world.zone(CombatTestCommand::HoldEventWrites(false)).await;
    let mut notices = Vec::new();
    message(&mut talk.bot, |message| {
        if let ServerMessage::Notice(notice) = message {
            notices.extend(notice.text);
        }
        (notices.len() == 2).then_some(())
    })
    .await;
    assert_eq!(notices, ["test.second", "test.third"]);
    assert_eq!(talk.stored().await.level, 2);
    talk.end().await;
}

/// NQS-023: a run's outcome names how it ended: one stopped by `events.max_steps` (here its least,
/// 16) reports "event reached its step limit" and keeps what it did up to the bound; a run of an
/// event the content does not have reports "event unavailable".
#[tokio::test]
async fn nqs_023_run_outcomes_name_the_step_limit_and_a_missing_event() {
    let _timed = Timed::start("nqs_023_steps");
    let increments = vec!["{op='give_money',amount=1}"; 17].join(",");
    let events = format!("[[event]]\nid=64\ndo=[{increments}]");
    let content = talk_content(&events, "return {}", "[events]\nmax_steps=16", "");
    let mut talk = Talk::start_as(content, GmLevel::GameMaster).await;
    let (result, _) = talk.gm("event 64").await;
    assert_eq!(result.text, "event reached its step limit", "{result:?}");
    assert_eq!(talk.stored().await.money, 16);
    let (result, _) = talk.gm("event 9999").await;
    assert_eq!(result.text, "event unavailable", "{result:?}");
    talk.end().await;
}

/// NQS-024, NQS-010: a talk run that waits behind a commit belongs to the NPC session it was
/// started in: when the character has talked to another NPC by its turn, it is dropped.
#[tokio::test]
async fn nqs_024_a_waiting_talk_run_needs_its_npc_session() {
    let _timed = Timed::start("nqs_024_waiting_talk");
    let events = "
[[event]]
id=1
do=[{op='give_money',amount=1}]
[[event]]
id=3
do=[{op='set_var',name='late',value=1},{op='notice',kind='system',text='test.second',to='self'}]
[[event]]
id=4
do=[{op='set_var',name='earlier',value=1}]
";
    let mut talk = Talk::start(talk_content(events, "return {}", "", "")).await;
    let server = talk.world.server();
    talk.world.zone(CombatTestCommand::HoldEventWrites(true)).await;
    talk.talk(1);
    timeout(WATCHDOG, async {
        while server.test_item_transfers(WORLD, 1, talk.character, None).await != Some((true, false)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the event write did not become pending");
    // NPC 11's talk (event 4), then NPC 10's (event 3), both behind the held run.
    talk.talk(11);
    talk.talk(10);
    zone_barrier(&mut talk.bot, talk.id).await;
    talk.world.zone(CombatTestCommand::HoldEventWrites(false)).await;
    talk.receive(|message| {
        matches!(message, ServerMessage::Notice(notice) if notice.text.as_deref() == Some("test.second"))
            .then_some(())
    })
    .await;
    let vars = talk.stored().await.events.vars;
    assert!(!vars.contains_key("earlier"), "{vars:?}");
    assert_eq!(vars.get("late"), Some(&1), "{vars:?}");
    talk.end().await;
}

/// NQS-024, WLD-094: the hp and mp a run's level refill sets reach the live character when either
/// changed: a damaged character refilled to the same mp keeps the refilled hp, and one with full
/// hp keeps the refilled mp (a later run's commit stores the live values).
#[tokio::test]
async fn nqs_024_a_refill_that_changes_only_hp_or_only_mp_reaches_the_character() {
    let _timed = Timed::start("nqs_024_refill");
    let events = "
[[event]]
id=66
do=[{op='give_experience',amount=60}]
[[event]]
id=67
do=[{op='give_money',amount=1}]
";
    let rules = "return {
        derive_stats = function(c)
            return { hp_max = 100, mp_max = 50, attack_interval = 1.5, attack_reach = 2, values = {} }
        end,
    }";
    let content = talk_content(events, rules, "", "")
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
    let world = Talk::world(content).await;
    let sage = world
        .player(Seed {
            hp: 30,
            ..Seed::new("StorySage").at(4.0, 4.0).gm(GmLevel::GameMaster)
        })
        .await;
    let second = world.player(Seed::new("Second").at(8.0, 8.0)).await;
    for (id, mp) in [(sage, 50), (second, 20)] {
        let mut state = world.saved(id).await;
        state.mp = mp;
        world
            .storage()
            .save_character_state(id, state)
            .unwrap()
            .await
            .unwrap();
    }
    let (_second_bot, _, _) = world.join("Second", second).await;
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    for line in ["event 66", "event 67", "event 66 Second", "event 67 Second"] {
        let (result, _) = talk.gm(line).await;
        assert_eq!(result.text, "event completed", "{line}: {result:?}");
    }
    let refilled = |state: &CharacterState| (state.level, state.hp, state.mp, state.money);
    assert_eq!(refilled(&talk.world.saved(sage).await), (2, 100, 50, 1));
    assert_eq!(refilled(&talk.world.saved(second).await), (2, 100, 50, 1));
    talk.end().await;
}

/// NQS-051, WLD-094: a level gained counts as gained experience for `offer_on_experience` even
/// when per-level experience leaves less than the run started with, so the level-up makes both
/// the level's offer and the experience's.
#[tokio::test]
async fn nqs_051_a_level_up_offers_even_when_per_level_experience_falls() {
    let _timed = Timed::start("nqs_051_per_level");
    let events = "[[event]]\nid=55\ndo=[{op='give_experience',amount=10}]";
    // Quest 91 is the login's one offer; 92 and 93 are left for the level-up's two (the level's
    // own and the gained experience's).
    let quests = "[[row]]\nid=91\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=3\n\
                  [[row]]\nid=92\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=2\n\
                  [[row]]\nid=93\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=1";
    let steps = "[[row]]\nquest=91\nstep=1\nvariant=0\n[[row]]\nquest=92\nstep=1\nvariant=0\n\
                 [[row]]\nquest=93\nstep=1\nvariant=0";
    let content = talk_content(events, "return {}", "[quests]\noffer_on_experience=true", "")
        .file(
            "profile/profile.toml",
            "name='synthetic'\nversion='1.0.0'\nprofile_api='3.0'\n\
             [parts]\nvalues=['looks','quests_party','level']",
        )
        .part("level", "experience_mode = 'per_level'\n")
        .file("tables/quests.toml", quests)
        .file("tables/quest_steps.toml", steps)
        .file("tables/classes.toml", CLASSES)
        .file("tables/levels.toml", LEVELS);
    let world = Talk::world(content).await;
    let sage = world
        .player(Seed::new("StorySage").at(4.0, 4.0).gm(GmLevel::GameMaster))
        .await;
    let mut state = world.saved(sage).await;
    state.experience = 40;
    world
        .storage()
        .save_character_state(sage, state)
        .unwrap()
        .await
        .unwrap();
    let mut talk = Talk::enter(world, "StorySage", sage).await;
    let (result, before) = talk.gm("event 55").await;
    assert_eq!(result.text, "event completed", "{result:?}");
    let mut seen = before;
    seen.extend(zone_barrier(&mut talk.bot, talk.id).await);
    let saved = talk.stored().await;
    assert_eq!((saved.level, saved.experience), (2, 0));
    assert_eq!(offered(&seen), [92, 93], "{seen:?}");
    talk.end().await;
}
