//! Quest runs (specs/48 NQS-041 – NQS-052) at the edges the other quest tests leave open: the
//! order a hand-in takes its needs in, the record a `quest_set` or `quest_counter` action leaves,
//! and the requests that change nothing.

use std::collections::BTreeMap;

use cs_bot::proto::{QuestAction, QuestCode, QuestRewardKind, QuestStatus, QuestUpdateReason};
use cs_storage::{QuestRecord, QuestStatus as StoredStatus};

use super::quests::{
    accept, dialog, npc_quest_list, quest_world, records, recv, request, result, seed_player, small_content,
    stored,
};
use super::*;

/// The held places of `state`: (area, index, item, count).
fn held(state: &CharacterState) -> Vec<(u8, u16, u32, u32)> {
    state
        .inventory
        .iter()
        .map(|slot| (slot.place.area, slot.place.index, slot.item.item, slot.item.count))
        .collect()
}

/// NQS-047 (Q-2078): a hand-in takes its consumed item needs from the bag areas first, then from
/// the other carried areas, the lowest-index place first within each area; a storage area is
/// never touched, though it holds the item; a locked place (ISV's item restrictions) is passed
/// over for the next one, and so is a place the hand-in would empty that may not be removed (the
/// item enabling a non-empty area).
#[tokio::test]
async fn nqs_047_a_hand_in_takes_bag_places_first_then_other_carried_areas() {
    let _timed = Timed::start("nqs_047_order");
    let areas = "[[row]]\nid=0\nkey='equipment'\nkind='worn'\n\
                 [[row]]\nid=1\nkey='bag'\nkind='bag'\nsize=8\n\
                 [[row]]\nid=2\nkey='storage'\nkind='storage'\nsize=8\n\
                 [[row]]\nid=5\nkey='pouch'\nkind='extra'\nsize=2\nenabled_by={area=1, index=5}\n";
    let quests = "[[row]]\nid=70\ntitle='test.quest'\n[[row]]\nid=71\ntitle='test.quest'\n\
                  [[row]]\nid=72\ntitle='test.quest'";
    let steps = "[[row]]\nquest=70\nstep=1\nvariant=0\nneeds=[{kind='item',item=501,count=3}]\n\
                 [[row]]\nquest=71\nstep=1\nvariant=0\nneeds=[{kind='item',item=502,count=1}]\n\
                 [[row]]\nquest=72\nstep=1\nvariant=0\nneeds=[{kind='item',item=503,count=1}]";
    let content = small_content("", "", quests, steps)
        .file("tables/inventory_areas.toml", areas)
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.item'\nweight=0\nstack_max=99\n\
             [[row]]\nid=502\nname='test.item'\nweight=0\n\
             [[row]]\nid=503\nname='test.item'\nweight=0\ncapacity=2",
        );
    let world = quest_world(content).await;
    let id = world
        .player(Seed::new("QuestSage").at(4.0, 4.0).items(vec![
            instance(1, 0, (1 << 48) + 900, 501, 1),
            instance(1, 1, (1 << 48) + 901, 501, 1),
            instance(2, 0, (1 << 48) + 902, 501, 5),
            instance(1, 2, (1 << 48) + 904, 502, 1),
            instance(1, 3, (1 << 48) + 905, 502, 1),
            instance(1, 4, (1 << 48) + 908, 502, 1),
            instance(1, 5, (1 << 48) + 906, 503, 1),
            instance(1, 6, (1 << 48) + 907, 503, 1),
            instance(1, 7, (1 << 48) + 909, 503, 1),
            instance(5, 0, (1 << 48) + 903, 501, 1),
            instance(5, 1, (1 << 48) + 910, 501, 1),
        ]))
        .await;
    let (mut bot, entity, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 70, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    request(&bot, 2, 70, QuestAction::Complete, None, None);
    result(&mut bot, Some(2), QuestCode::Ok).await;
    let saved = world.saved(id).await;
    assert_eq!(saved.events.quests[&70].status, StoredStatus::Done);
    // Both bag places, then the pouch's lower place; the storage's five stay.
    assert_eq!(
        held(&saved),
        [
            (1, 2, 502, 1),
            (1, 3, 502, 1),
            (1, 4, 502, 1),
            (1, 5, 503, 1),
            (1, 6, 503, 1),
            (1, 7, 503, 1),
            (2, 0, 501, 5),
            (5, 1, 501, 1)
        ]
    );

    // The lowest place is locked: the next one is taken, not the highest.
    world
        .zone(CombatTestCommand::ItemRestrictions {
            entity,
            locked: Some(ItemPlace { area: 1, index: 2 }),
        })
        .await;
    request(&bot, 3, 71, QuestAction::Start, None, None);
    result(&mut bot, Some(3), QuestCode::Ok).await;
    request(&bot, 4, 71, QuestAction::Complete, None, None);
    result(&mut bot, Some(4), QuestCode::Ok).await;
    assert_eq!(
        held(&world.saved(id).await),
        [
            (1, 2, 502, 1),
            (1, 4, 502, 1),
            (1, 5, 503, 1),
            (1, 6, 503, 1),
            (1, 7, 503, 1),
            (2, 0, 501, 5),
            (5, 1, 501, 1)
        ]
    );

    // The lowest place enables the pouch, which still holds an item: the next one is taken.
    request(&bot, 5, 72, QuestAction::Start, None, None);
    result(&mut bot, Some(5), QuestCode::Ok).await;
    request(&bot, 6, 72, QuestAction::Complete, None, None);
    result(&mut bot, Some(6), QuestCode::Ok).await;
    assert_eq!(
        held(&world.saved(id).await),
        [
            (1, 2, 502, 1),
            (1, 4, 502, 1),
            (1, 5, 503, 1),
            (1, 7, 503, 1),
            (2, 0, 501, 5),
            (5, 1, 501, 1)
        ]
    );
    world.end().await;
}

/// NQS-047 (Q-2081): a hand-in takes consumed items in ISV-034's order: the `bag` areas by
/// ascending id (1 before 6), then the `extra` areas (3, though its id lies between the bags),
/// then the worn places last (area 7, though its id is the highest), lowest index first within
/// each area. Each completion takes one, so the order is seen place by place.
#[tokio::test]
async fn nqs_047_a_hand_in_takes_bag_areas_by_ascending_id_then_extra_then_worn() {
    let _timed = Timed::start("nqs_047_area_order");
    let areas = "[[row]]\nid=1\nkey='bag'\nkind='bag'\nsize=4\n\
                 [[row]]\nid=2\nkey='storage'\nkind='storage'\nsize=4\n\
                 [[row]]\nid=3\nkey='pouch'\nkind='extra'\nsize=2\n\
                 [[row]]\nid=6\nkey='sack'\nkind='bag'\nsize=4\n\
                 [[row]]\nid=7\nkey='equipment'\nkind='worn'\n";
    let quests = (80..84)
        .map(|id| format!("[[row]]\nid={id}\ntitle='test.quest'\n"))
        .collect::<String>();
    let steps = (80..84)
        .map(|id| {
            format!("[[row]]\nquest={id}\nstep=1\nvariant=0\nneeds=[{{kind='item',item=501,count=1}}]\n")
        })
        .collect::<String>();
    let content = small_content("", "", &quests, &steps)
        .file("tables/inventory_areas.toml", areas)
        .file(
            "tables/items.toml",
            "[[row]]\nid=501\nname='test.item'\nweight=0\nstack_max=99",
        );
    let world = quest_world(content).await;
    let id = world
        .player(Seed::new("QuestSage").at(4.0, 4.0).items(vec![
            instance(1, 2, (1 << 48) + 920, 501, 1),
            instance(2, 0, (1 << 48) + 921, 501, 5),
            instance(3, 1, (1 << 48) + 922, 501, 1),
            instance(6, 0, (1 << 48) + 923, 501, 1),
            instance(7, 0, (1 << 48) + 924, 501, 1),
        ]))
        .await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    let mut expected = vec![
        (1, 2, 501, 1),
        (2, 0, 501, 5),
        (3, 1, 501, 1),
        (6, 0, 501, 1),
        (7, 0, 501, 1),
    ];
    // Bag 1, then bag 6, then the pouch, then the worn place; the storage's five stay.
    for (quest, taken) in (80..84).zip([(1, 2), (6, 0), (3, 1), (7, 0)]) {
        let tag = u16::try_from(quest - 80).unwrap() * 2;
        request(&bot, tag + 1, quest, QuestAction::Start, None, None);
        result(&mut bot, Some(tag + 1), QuestCode::Ok).await;
        request(&bot, tag + 2, quest, QuestAction::Complete, None, None);
        result(&mut bot, Some(tag + 2), QuestCode::Ok).await;
        expected.retain(|&(area, index, _, _)| (area, index) != taken);
        assert_eq!(
            held(&world.saved(id).await),
            expected,
            "quest {quest} took {taken:?}"
        );
    }
    world.end().await;
}

/// NQS-022, NQS-047, NQS-011: a `quest_complete` action without its own `pick`, run by a dialogue
/// choice, completes with the `pick` of the `NpcAnswer` that chose it, so only the named `pick`
/// reward is given.
#[tokio::test]
async fn nqs_022_047_a_choice_event_completes_with_the_answer_pick() {
    let _timed = Timed::start("nqs_047_pick");
    let events = "
[[event]]
id=30
do=[{op='menu',text='test.menu',choices=[{label='test.pick',event=31}]}]
[[event]]
id=31
do=[{op='quest_complete',quest=73},{op='say',text='test.done'}]
";
    let quests = "[[row]]\nid=73\ntitle='test.quest'";
    let steps = "[[row]]\nquest=73\nstep=1\nvariant=0\n\
                 rewards=[{kind='money',count=5,pick=1},{kind='money',count=7,pick=1}]";
    let world = quest_world(small_content(events, "", quests, steps)).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 73, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    bot.gm_command("event 30").unwrap();
    let menu = dialog(&mut bot, None).await;
    accept(&bot, menu.token, 0, Some(1));
    assert_eq!(dialog(&mut bot, None).await.text, "test.done");
    let saved = world.saved(id).await;
    assert_eq!(saved.events.quests[&73].status, StoredStatus::Done);
    assert_eq!(saved.money, 7);
    world.end().await;
}

/// NQS-042, NQS-047 (Q-1498): a `national_points` reward is applied to the character's standing as
/// WAR-042 does, in the completion's commit, and reported in `QuestReward`; the `SelfStats` sent
/// before the quest messages already carries WAR-042's points stat and monthly stat (a completion
/// that changes no level, class or point pool), and the committed delta adds to the character's
/// tally in the zone's open war.
#[tokio::test]
async fn nqs_047_a_national_points_reward_reaches_the_stored_standing() {
    let _timed = Timed::start("nqs_047_points");
    let quests = "[[row]]\nid=74\ntitle='test.quest'";
    let steps = "[[row]]\nquest=74\nstep=1\nvariant=0\nrewards=[{kind='national_points',count=250}]";
    let content = small_content("", "", quests, steps)
        .file(
            "profile/profile.toml",
            "name='synthetic'\nversion='1.0.0'\nprofile_api='3.0'\n[parts]\nvalues=['looks','quests_party','war']",
        )
        .file(
            "profile/war.toml",
            "[points]\nstat = 'war_credit'\nmin = 0\nmax = 300\n\n\
             [[war]]\nid = 7\nname = 'test.quest'\nzones = [1]\nnations = [1, 2]\n\
             victory = ['fewer_dead']\nclosing = [{ at = 0, action = 'end' }]\n",
        )
        .file(
            "tables/stats.toml",
            "[[row]]\nid=31\nkey='war_credit'\n[[row]]\nid=32\nkey='national_points_month'",
        );
    let world = quest_world(content).await;
    let id = world
        .player(Seed::new("QuestSage").at(4.0, 4.0).gm(GmLevel::Administrator))
        .await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    assert!(gm(&mut bot, "war open 7").await.contains('7'));
    request(&bot, 1, 74, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    request(&bot, 2, 74, QuestAction::Complete, None, None);
    let mut stats = Vec::new();
    let reward = recv(&mut bot, |message| match message {
        ServerMessage::SelfStats(sent) => {
            let value = |id| {
                sent.stats
                    .iter()
                    .find(|stat| stat.id == id)
                    .map(|stat| stat.value)
            };
            stats.push((value(31), value(32)));
            None
        }
        ServerMessage::QuestReward(reward) => Some(reward),
        _ => None,
    })
    .await;
    assert_eq!(stats.last(), Some(&(Some(250), Some(250))), "{stats:?}");
    assert_eq!(
        reward
            .rewards
            .iter()
            .map(|entry| (entry.kind, entry.count))
            .collect::<Vec<_>>(),
        [(QuestRewardKind::NationalPoints, 250)]
    );
    result(&mut bot, Some(2), QuestCode::Ok).await;
    let saved = world.saved(id).await;
    assert_eq!((saved.standing.points, saved.standing.points_month), (250, 250));
    // WAR-042: the open war's tally is saved with the war instance.
    world.war_tick().await.unwrap();
    let wars = world.storage().stored_wars(WORLD).unwrap().await.unwrap();
    let war = wars.instances.iter().find(|war| war.war == 7).unwrap();
    assert_eq!(war.tallies.get(&id).map(|tally| tally.points), Some(250));
    world.end().await;
}

/// NQS-047, NQS-022's item rule: a locked place (ISV's item restrictions) that an item reward leaves
/// unchanged does not refuse the completion; the reward goes to a free place.
#[tokio::test]
async fn nqs_047_a_locked_place_the_reward_leaves_unchanged_does_not_refuse_it() {
    let _timed = Timed::start("nqs_047_locked");
    let quests = "[[row]]\nid=75\ntitle='test.quest'";
    let steps = "[[row]]\nquest=75\nstep=1\nvariant=0\nrewards=[{kind='item',item=501,count=2}]";
    let content = small_content("", "", quests, steps).file(
        "tables/items.toml",
        "[[row]]\nid=501\nname='test.item'\nweight=0\nstack_max=99\n\
         [[row]]\nid=502\nname='test.item'\nweight=0",
    );
    let world = quest_world(content).await;
    let id = world
        .player(
            Seed::new("QuestSage")
                .at(4.0, 4.0)
                .items(vec![instance(1, 0, (1 << 48) + 900, 502, 1)]),
        )
        .await;
    let (mut bot, entity, _) = world.join("QuestSage", id).await;
    world
        .zone(CombatTestCommand::ItemRestrictions {
            entity,
            locked: Some(ItemPlace { area: 1, index: 0 }),
        })
        .await;
    request(&bot, 1, 75, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    request(&bot, 2, 75, QuestAction::Complete, None, None);
    result(&mut bot, Some(2), QuestCode::Ok).await;
    assert_eq!(held(&world.saved(id).await), [(1, 0, 502, 1), (1, 1, 501, 2)]);
    world.end().await;
}

/// NQS-042, NQS-047: `stat_points` and `skill_points` rewards add to the character's free point
/// pools (the profile's `free_stat_points` and `free_skill_points` stats) in the completion's commit.
#[tokio::test]
async fn nqs_047_point_rewards_add_to_the_free_point_pools() {
    let _timed = Timed::start("nqs_047_free_points");
    let quests = "[[row]]\nid=76\ntitle='test.quest'";
    let steps = "[[row]]\nquest=76\nstep=1\nvariant=0\n\
                 rewards=[{kind='stat_points',count=3},{kind='skill_points',count=2}]";
    let content = small_content("", "", quests, steps).file(
        "tables/stats.toml",
        "[[row]]\nid=30\nkey='free_stat_points'\n[[row]]\nid=31\nkey='free_skill_points'",
    );
    let world = quest_world(content).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 76, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    request(&bot, 2, 76, QuestAction::Complete, None, None);
    result(&mut bot, Some(2), QuestCode::Ok).await;
    let pools: BTreeMap<u16, i32> = world
        .saved(id)
        .await
        .stats
        .iter()
        .map(|stat| (stat.id, stat.value))
        .collect();
    assert_eq!(pools, BTreeMap::from([(30, 3), (31, 2)]));
    world.end().await;
}

/// NQS-043, NQS-044, NQS-049: a restart of a `done` quest keeps its `completions` and the
/// `completed_at` of its last completion (no completion happened since), and sets `started_at`.
#[tokio::test]
async fn nqs_049_a_restart_keeps_completions_and_the_last_completion_time() {
    let _timed = Timed::start("nqs_049_restart");
    let quests = "[[row]]\nid=77\ntitle='test.quest'\nrepeat='unlimited'";
    let steps = "[[row]]\nquest=77\nstep=1\nvariant=0\nkills=[{templates=[18],count=1}]";
    let world = quest_world(small_content("", "", quests, steps)).await;
    let done = stored(StoredStatus::Done, 1, 2, Some(1_000));
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::from([(77, done)])).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    let now = u64::try_from(world.storage_now()).unwrap();
    request(&bot, 1, 77, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    let record = records(&world, id).await[&77];
    assert_eq!(
        (
            record.status,
            record.completions,
            record.completed_at,
            record.started_at
        ),
        (StoredStatus::Active, 2, Some(1_000), Some(now))
    );
    world.end().await;
}

/// Every `QuestUpdate` of `quest` (reason, step, status) up to the `QuestResult` of `seq`.
async fn updates_until_result(
    bot: &mut Bot,
    quest: u32,
    seq: u16,
) -> Vec<(QuestUpdateReason, u8, QuestStatus)> {
    let mut seen = Vec::new();
    recv(bot, |message| match message {
        ServerMessage::QuestUpdate(update) if update.record.quest == quest => {
            seen.push((update.reason, update.record.step, update.record.status));
            None
        }
        ServerMessage::QuestResult(result) if result.seq == Some(seq) => {
            assert_eq!(result.code, QuestCode::Ok, "{result:?}");
            Some(())
        }
        _ => None,
    })
    .await;
    seen
}

/// NQS-041, NQS-043: a `start_event` that changes the record it started (to another step, or out of
/// progress) leaves `QuestUpdate { start }` describing the start (step 1, `active`); the hook's own
/// `QuestUpdate { set }` follows with the record it left, which is what is stored.
#[tokio::test]
async fn nqs_041_043_a_start_hook_that_changes_the_record_follows_the_start_update() {
    let _timed = Timed::start("nqs_041_start_hook");
    let events = "
[[event]]
id=40
do=[{op='quest_set',quest=78,status='active',step=2}]
[[event]]
id=41
do=[{op='quest_set',quest=79,status='done',step=1}]
";
    let quests = "[[row]]\nid=78\ntitle='test.quest'\n[[row]]\nid=79\ntitle='test.quest'";
    let steps = "[[row]]\nquest=78\nstep=1\nvariant=0\nkills=[{templates=[18],count=1}]\n\
                 [[row]]\nquest=78\nstep=2\nvariant=0\nkills=[{templates=[18],count=1}]\n\
                 [[row]]\nquest=79\nstep=1\nvariant=0\nkills=[{templates=[18],count=1}]";
    let scripts = "[[row]]\nquest=78\nstart_event=40\n[[row]]\nquest=79\nstart_event=41";
    let content = small_content(events, "", quests, steps).file("tables/quest_scripts.toml", scripts);
    let world = quest_world(content).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 78, QuestAction::Start, None, None);
    assert_eq!(
        updates_until_result(&mut bot, 78, 1).await,
        [
            (QuestUpdateReason::Start, 1, QuestStatus::Active),
            (QuestUpdateReason::Set, 2, QuestStatus::Active)
        ]
    );
    request(&bot, 2, 79, QuestAction::Start, None, None);
    assert_eq!(
        updates_until_result(&mut bot, 79, 2).await,
        [
            (QuestUpdateReason::Start, 1, QuestStatus::Active),
            (QuestUpdateReason::Set, 1, QuestStatus::Done)
        ]
    );
    let saved = records(&world, id).await;
    assert_eq!(
        (saved[&78].step, saved[&78].status, saved[&79].status),
        (2, StoredStatus::Active, StoredStatus::Done)
    );
    world.end().await;
}

/// NQS-047: a step handed in at an NPC needs an open NPC session with an NPC of that template, in
/// range: the NPC standing in range without a session is `too_far`, and so is the session's NPC
/// moved out of range before any session check has closed the session; back in range, the same
/// request completes the step.
#[tokio::test]
async fn nqs_047_a_hand_in_npc_in_range_needs_an_open_session() {
    let _timed = Timed::start("nqs_047_session");
    let quests = "[[row]]\nid=80\ntitle='test.quest'";
    let steps = "[[row]]\nquest=80\nstep=1\nvariant=0\nnpc=4";
    let world = quest_world(small_content("", "", quests, steps)).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, entry) = world.join("QuestSage", id).await;
    let npc = entry.npcs().find(|npc| npc.template == 4).unwrap().id;
    request(&bot, 1, 80, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    request(&bot, 2, 80, QuestAction::Complete, Some(npc), None);
    result(&mut bot, Some(2), QuestCode::TooFar).await;
    assert_eq!(records(&world, id).await[&80].status, StoredStatus::Ready);
    npc_quest_list(&mut bot, npc).await;
    // No tick runs between the move and the request, so the session is still open.
    world
        .zone(CombatTestCommand::MoveNpc(npc, [16.0, 0.0, 4.0]))
        .await;
    request(&bot, 3, 80, QuestAction::Complete, Some(npc), None);
    result(&mut bot, Some(3), QuestCode::TooFar).await;
    world.zone(CombatTestCommand::MoveNpc(npc, [4.0, 0.0, 4.0])).await;
    request(&bot, 4, 80, QuestAction::Complete, Some(npc), None);
    result(&mut bot, Some(4), QuestCode::Ok).await;
    assert_eq!(records(&world, id).await[&80].status, StoredStatus::Done);
    world.end().await;
}

/// NQS-023, NQS-026: a quest hook run by a request is the run's first level, as a talk's event is:
/// a hook that runs itself gives money 16 times (`events.max_depth`), not 17.
#[tokio::test]
async fn nqs_023_026_a_request_hook_counts_as_the_first_nesting_level() {
    let _timed = Timed::start("nqs_023_hook_depth");
    let events = "[[event]]\nid=43\ndo=[{op='give_money',amount=1},{op='run',event=43}]";
    let quests = "[[row]]\nid=83\ntitle='test.quest'";
    let steps = "[[row]]\nquest=83\nstep=1\nvariant=0\nkills=[{templates=[18],count=1}]";
    let scripts = "[[row]]\nquest=83\nstart_event=43";
    let content = small_content(events, "", quests, steps).file("tables/quest_scripts.toml", scripts);
    let world = quest_world(content).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 83, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    assert_eq!(world.saved(id).await.money, 16);
    world.end().await;
}

/// NQS-023, NQS-046, NQS-047: the item a completion gives is counted for the other quests that need
/// it before the `complete_event` runs, so the hook already sees that quest `ready`.
#[tokio::test]
async fn nqs_046_047_a_complete_hook_sees_the_readiness_the_reward_caused() {
    let _timed = Timed::start("nqs_046_hook_ready");
    let events = "
[[event]]
id=44
when=[{op='quest',quest=81,status=['ready']}]
do=[{op='set_var',name='saw_ready',value=1}]
";
    let quests = "[[row]]\nid=81\ntitle='test.quest'\n[[row]]\nid=82\ntitle='test.quest'";
    let steps = "[[row]]\nquest=81\nstep=1\nvariant=0\nneeds=[{kind='item',item=501,count=1}]\n\
                 [[row]]\nquest=82\nstep=1\nvariant=0\nrewards=[{kind='item',item=501,count=1}]";
    let scripts = "[[row]]\nquest=82\ncomplete_event=44";
    let content = small_content(events, "", quests, steps).file("tables/quest_scripts.toml", scripts);
    let world = quest_world(content).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    for (seq, quest, action) in [
        (1, 81, QuestAction::Start),
        (2, 82, QuestAction::Start),
        (3, 82, QuestAction::Complete),
    ] {
        request(&bot, seq, quest, action, None, None);
        result(&mut bot, Some(seq), QuestCode::Ok).await;
    }
    let saved = world.saved(id).await;
    assert_eq!(saved.events.quests[&81].status, StoredStatus::Ready);
    assert_eq!(saved.events.vars.get("saw_ready"), Some(&1));
    world.end().await;
}

/// NQS-022 `quest_set`: setting the record's own step and variant keeps its kill counters; moving it
/// to another step starts that step's counters at 0.
#[tokio::test]
async fn nqs_022_quest_set_keeps_counters_on_the_same_step_only() {
    let _timed = Timed::start("nqs_022_quest_set_counters");
    let events = "
[[event]]
id=45
do=[{op='quest_set',quest=84,status='active',step=1}]
[[event]]
id=46
do=[{op='quest_set',quest=84,status='active',step=2}]
";
    let quests = "[[row]]\nid=84\ntitle='test.quest'";
    let steps = "[[row]]\nquest=84\nstep=1\nvariant=0\nkills=[{templates=[18],count=3}]\n\
                 [[row]]\nquest=84\nstep=2\nvariant=0\nkills=[{templates=[18],count=3}]";
    let world = quest_world(small_content(events, "", quests, steps)).await;
    let record = QuestRecord {
        counters: [2, 0, 0, 0],
        ..stored(StoredStatus::Active, 1, 0, None)
    };
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::from([(84, record)])).await;
    let (mut bot, _, _) = world.join("QuestSage", id).await;
    assert_eq!(gm(&mut bot, "event 45").await, "event completed");
    assert_eq!(
        records(&world, id).await[&84].counters,
        [2, 0, 0, 0],
        "the same step keeps its counters"
    );
    assert_eq!(gm(&mut bot, "event 46").await, "event completed");
    let moved = records(&world, id).await[&84];
    assert_eq!((moved.step, moved.counters), (2, [0; 4]));
    world.end().await;
}

/// The quests of the popup offers among `messages`.
fn offers(messages: &[ServerMessage]) -> Vec<u32> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::NpcDialog(dialogue) => dialogue.quest.as_ref().map(|quest| quest.quest),
            _ => None,
        })
        .collect()
}

/// NQS-051: a `quest_set` is not a completion: without `quests.offer_requires` it makes no
/// automatic offer, whatever status it sets; a completion then offers the next quest.
#[tokio::test]
async fn nqs_051_a_quest_set_without_offer_requires_makes_no_offer() {
    let _timed = Timed::start("nqs_051_quest_set");
    let events = "
[[event]]
id=47
do=[{op='quest_set',quest=87,status='active',step=1}]
[[event]]
id=48
do=[{op='quest_set',quest=88,status='done',step=1}]
";
    let quests = "[[row]]\nid=85\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=2\n\
                  [[row]]\nid=86\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=1\n\
                  [[row]]\nid=87\ntitle='test.quest'\n[[row]]\nid=88\ntitle='test.quest'";
    let steps = "[[row]]\nquest=85\nstep=1\nvariant=0\n[[row]]\nquest=86\nstep=1\nvariant=0\n\
                 [[row]]\nquest=87\nstep=1\nvariant=0\n[[row]]\nquest=88\nstep=1\nvariant=0";
    let world = quest_world(small_content(events, "", quests, steps)).await;
    let id = seed_player(&world, "QuestSage", 1, BTreeMap::new()).await;
    let (mut bot, entity, _) = world.join("QuestSage", id).await;
    // The login's one offer: the higher priority.
    assert_eq!(dialog(&mut bot, None).await.quest.unwrap().quest, 85);
    for event in ["event 47", "event 48"] {
        assert_eq!(gm(&mut bot, event).await, "event completed");
        let seen = zone_barrier(&mut bot, entity).await;
        assert_eq!(offers(&seen), [0u32; 0], "{event}: {seen:?}");
    }
    assert_eq!(records(&world, id).await[&88].status, StoredStatus::Done);
    // A completion offers the next quest not yet offered.
    request(&bot, 1, 87, QuestAction::Complete, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    assert_eq!(dialog(&mut bot, None).await.quest.unwrap().quest, 86);
    world.end().await;
}

/// NQS-047: a ready step whose only held needed item sits in a locked place (ISV's item
/// restrictions) cannot take it: the completion is answered `requirements` and changes nothing.
#[tokio::test]
async fn nqs_047_a_need_held_only_in_a_locked_place_is_answered_requirements() {
    let _timed = Timed::start("nqs_047_locked_need");
    let quests = "[[row]]\nid=89\ntitle='test.quest'";
    let steps = "[[row]]\nquest=89\nstep=1\nvariant=0\nneeds=[{kind='item',item=501,count=1}]";
    let world = quest_world(small_content("", "", quests, steps)).await;
    let id = world
        .player(
            Seed::new("QuestSage")
                .at(4.0, 4.0)
                .items(vec![instance(1, 0, (1 << 48) + 900, 501, 1)]),
        )
        .await;
    let (mut bot, entity, _) = world.join("QuestSage", id).await;
    request(&bot, 1, 89, QuestAction::Start, None, None);
    result(&mut bot, Some(1), QuestCode::Ok).await;
    world
        .zone(CombatTestCommand::ItemRestrictions {
            entity,
            locked: Some(ItemPlace { area: 1, index: 0 }),
        })
        .await;
    request(&bot, 2, 89, QuestAction::Complete, None, None);
    result(&mut bot, Some(2), QuestCode::Requirements).await;
    let saved = world.saved(id).await;
    assert_eq!(saved.events.quests[&89].status, StoredStatus::Ready);
    assert_eq!(held(&saved), [(1, 0, 501, 1)]);
    world.end().await;
}
