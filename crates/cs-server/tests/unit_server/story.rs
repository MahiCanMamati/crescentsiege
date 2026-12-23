//! The `story_scene` event action on the running server (specs/4F BLS-020, BLS-021).

use cs_bot::proto::{PartyAnswer, PartyInvite, StoryScene};

use super::*;

const EVENTS: &str = "format = 1
[[event]]
id = 1
do = [
  {op = 'give_money', amount = 19},
  {op = 'story_scene', scene = 7, to = 'zone'},
  {op = 'story_scene', scene = 8},
]
[[event]]
id = 3
do = [{op = 'story_scene', scene = 9, to = 'party'}]
";

fn story_content() -> Content {
    Content::new()
        .file(
            "profile/profile.toml",
            "name = 'synthetic'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['looks', 'quests_party']\n",
        )
        .file("profile/world/quests_party.toml", "[party]\nsame_zone = false\ninvite_interval = 0.0\n")
        .templates("[[row]]\nid = 1\nkind = 'npc'\n[[row]]\nid = 10\nkind = 'npc'\n")
        .combat(
            "[[row]]\nid = 1\naggression = 'peaceful'\ntalk = 'event'\ntalk_arg = 1\n\
             [[row]]\nid = 10\naggression = 'peaceful'\ntalk = 'event'\ntalk_arg = 3\n",
        )
        .zone(
            "[[spawn]]\ntemplate = 1\nposition = [4.0, 0.0, 5.0]\nheading = 0.0\n\
             [[spawn]]\ntemplate = 10\nposition = [5.0, 0.0, 5.0]\nheading = 0.0\n",
        )
        .file("events/global.csevt", EVENTS)
}

fn is_scene(message: &ServerMessage) -> bool {
    matches!(message, ServerMessage::StoryScene(_))
}

async fn scene(bot: &mut Bot, scene: u32) {
    let shown = message(bot, |message| is_scene(&message).then_some(message)).await;
    assert_eq!(shown, ServerMessage::StoryScene(StoryScene { scene }));
}

/// No (further) scene reached `bot` before a round trip through its session.
async fn no_scene(bot: &mut Bot) {
    let seen = session_barrier(bot).await;
    assert!(!seen.iter().any(is_scene), "{seen:?}");
}

/// BLS-020, BLS-021: `story_scene` sends `StoryScene { scene }` to the run's character (`self`,
/// the default), every living player of its zone (`zone`) or the members of its party in its zone
/// (`party`), after the event's earlier actions are committed; dead characters, players of
/// another zone and anyone the audience leaves out get nothing, and nothing else sends a scene.
#[tokio::test]
async fn bls_020_021_story_scene_audiences_skip_the_dead_and_other_zones() {
    let _timed = Timed::start("bls_020_021");
    let world = World::start(story_content()).await;
    let caller_id = world.player(Seed::new("Caller")).await;
    let ally_id = world.player(Seed::new("Ally").at(5.0, 4.0)).await;
    let passerby_id = world.player(Seed::new("Passerby").at(70.0, 4.0)).await;
    let distant_id = world
        .player(Seed {
            zone: 2,
            ..Seed::new("Distant")
        })
        .await;
    let fallen_id = world
        .player(Seed {
            hp: 0,
            ..Seed::new("Fallen").at(5.0, 4.0)
        })
        .await;
    let (mut caller, caller_entity, entry) = world.join("Caller", caller_id).await;
    let npc = |template| entry.npcs().find(|spawn| spawn.template == template).unwrap().id;
    let (mut ally, _, _) = world.join("Ally", ally_id).await;
    let (mut passerby, _, _) = world.join("Passerby", passerby_id).await;
    let (mut distant, _, _) = world.join("Distant", distant_id).await;
    let (mut fallen, _, fallen_entry) = world.join("Fallen", fallen_id).await;
    assert_eq!(fallen_entry.stats.unwrap().hp, 0);
    for (bot, id, name) in [
        (&mut ally, ally_id, "Ally"),
        (&mut distant, distant_id, "Distant"),
    ] {
        caller.party_invite(PartyInvite { name: name.into() }).unwrap();
        message(bot, |message| {
            matches!(message, ServerMessage::PartyInvited(invite) if invite.from == caller_id.0).then_some(())
        })
        .await;
        bot.party_answer(PartyAnswer {
            from: caller_id.0,
            accept: true,
            blocked: false,
        })
        .unwrap();
        message(&mut caller, |message| {
            matches!(message, ServerMessage::PartyMember(joined) if joined.member.id == id.0).then_some(())
        })
        .await;
    }

    // `zone` then `self`: the caller sees both, its zone's living players the first.
    caller.interact(npc(1)).unwrap();
    scene(&mut caller, 7).await;
    scene(&mut caller, 8).await;
    scene(&mut ally, 7).await;
    scene(&mut passerby, 7).await;
    assert_eq!(world.saved(caller_id).await.money, 19);
    let seen = zone_barrier(&mut caller, caller_entity).await;
    assert!(!seen.iter().any(is_scene), "{seen:?}");
    for bot in [&mut ally, &mut passerby, &mut distant, &mut fallen] {
        no_scene(bot).await;
    }

    // `party`: the caller and its party in its zone, not the member in zone 2.
    caller.interact(npc(10)).unwrap();
    scene(&mut caller, 9).await;
    scene(&mut ally, 9).await;
    let seen = zone_barrier(&mut caller, caller_entity).await;
    assert!(!seen.iter().any(is_scene), "{seen:?}");
    for bot in [&mut ally, &mut passerby, &mut distant, &mut fallen] {
        no_scene(bot).await;
    }
    drop((caller, ally, passerby, distant, fallen));
    world.end().await;
}

/// BLS-020: a scene ordered after a `teleport` to another zone in the same run still reaches the
/// run's character, through its session, once the move is under way.
#[tokio::test]
async fn bls_020_a_scene_after_a_zone_changing_teleport_reaches_the_character() {
    let _timed = Timed::start("bls_020_after_teleport");
    let content = Content::new().file(
        "events/global.csevt",
        "format = 1
[[event]]
id = 5
do = [
  {op = 'teleport', zone = 2, position = [4.0, 0.0, 4.0]},
  {op = 'story_scene', scene = 11},
]
",
    );
    let world = World::start(content).await;
    let traveller = world.player(Seed::new("Traveller").gm(GmLevel::GameMaster)).await;
    let (mut bot, _, _) = world.join("Traveller", traveller).await;
    bot.gm_command("event 5 Traveller").unwrap();
    scene(&mut bot, 11).await;
    world.end().await;
}

/// REF-030's login scenes (Q-2224): `on_login` (72) and quest 50's popup `offer_event` (80) each run a
/// `story_scene`; NPC 1's talk (event 1) runs another; event 75 is a scene-less barrier run.
fn login_scene_content() -> Content {
    super::quests::small_content(
        "[[event]]\nid=1\ndo=[{op='story_scene',scene=21}]\n\
         [[event]]\nid=72\ndo=[{op='set_var',name='logins',add=1},{op='story_scene',scene=11}]\n\
         [[event]]\nid=75\ndo=[{op='set_var',name='barrier',add=1}]\n\
         [[event]]\nid=80\ndo=[{op='story_scene',scene=12}]\n",
        "[events]\non_login=72",
        "[[row]]\nid=50\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=8\n",
        "[[row]]\nquest=50\nstep=1\nvariant=0\n",
    )
    .file("tables/quest_scripts.toml", "[[row]]\nquest=50\noffer_event=80\n")
}

/// The scenes sent before the reply of a GM run of event 75: runs of one character are serialised, so the reply
/// follows the login's own runs (the login event, then the automatic offer).
async fn scenes_before_barrier(bot: &mut Bot) -> Vec<u32> {
    bot.gm_command("event 75").unwrap();
    let seen = until(bot, |message| matches!(message, ServerMessage::GmResult(_))).await;
    match seen.last() {
        Some(ServerMessage::GmResult(result)) => assert!(result.ok, "{result:?}"),
        other => panic!("{other:?}"),
    }
    seen.iter()
        .filter_map(|message| match message {
            ServerMessage::StoryScene(StoryScene { scene }) => Some(*scene),
            _ => None,
        })
        .collect()
}

/// REF-030, BLC-041, MSG-166 (Q-2224): `skip_login_story_scenes_for_test`, set before a character's login (no
/// session yet), drops the `StoryScene` of that login's own triggers (the `on_login` event and the automatic popup
/// offer's `offer_event`) and nothing else of those runs; a scene from another trigger in that session (an NPC's
/// talk) still arrives; the next login, not armed again, sends both again; a character never armed gets both.
#[tokio::test]
async fn ref_030_q2224_skip_login_story_scenes_drops_only_that_logins_own_scenes() {
    let _timed = Timed::start("ref_030_q2224");
    let world = World::start(login_scene_content()).await;
    let plain_id =
        super::quests::seed_player(&world, "PlainLogin", 1, std::collections::BTreeMap::new()).await;
    let armed_id =
        super::quests::seed_player(&world, "ArmedLogin", 1, std::collections::BTreeMap::new()).await;

    // Never armed: the login event's scene, then the automatic offer's.
    let (mut plain, _, _) = world.join("PlainLogin", plain_id).await;
    assert_eq!(scenes_before_barrier(&mut plain).await, [11, 12]);

    // Armed before its session exists: that login sends neither, though its login event still commits.
    world
        .server()
        .skip_login_story_scenes_for_test(WORLD, armed_id)
        .unwrap();
    let (mut armed, entity, entry) = world.join("ArmedLogin", armed_id).await;
    assert_eq!(scenes_before_barrier(&mut armed).await, [] as [u32; 0]);
    assert_eq!(world.saved(armed_id).await.events.vars.get("logins"), Some(&1));
    // Another trigger's scene in the same session is not dropped.
    let npc = entry.npcs().find(|npc| npc.template == 1).unwrap().id;
    armed.interact(npc).unwrap();
    scene(&mut armed, 21).await;
    let seen = zone_barrier(&mut armed, entity).await;
    assert!(!seen.iter().any(is_scene), "{seen:?}");

    // The mark is consumed by that login: the next one, not armed again, sends both scenes.
    armed.logout().await.unwrap();
    world.released("ArmedLogin").await;
    let (mut again, _, _) = world.join("ArmedLogin", armed_id).await;
    assert_eq!(scenes_before_barrier(&mut again).await, [11, 12]);
    assert_eq!(world.saved(armed_id).await.events.vars.get("logins"), Some(&2));
    drop((plain, again));
    world.end().await;
}

/// The scenes sent before the replies of `rounds` GM runs of event 75 in turn. Each reply waits behind the runs
/// queued before its run; a run that a commit sets off queues behind that GM run, so a later round waits for it.
async fn scenes_through_barriers(bot: &mut Bot, rounds: usize) -> Vec<u32> {
    let mut scenes = Vec::new();
    for _ in 0..rounds {
        scenes.extend(scenes_before_barrier(bot).await);
    }
    scenes
}

/// A login of [`cascade_login`]: its session, entity, entry and character, and the scenes of its cascade.
struct CascadeLogin {
    bot: Bot,
    entity: EntityId,
    entry: ZoneEntry,
    id: CharId,
    scenes: Vec<u32>,
}

/// Seeds `name`, arms its login with `skip_login_story_scenes_for_test` when `armed`, logs it in and collects
/// the scenes of the login's cascade (three barrier rounds).
async fn cascade_login(world: &World, name: &str, armed: bool) -> CascadeLogin {
    let id = super::quests::seed_player(world, name, 1, std::collections::BTreeMap::new()).await;
    if armed {
        world
            .server()
            .skip_login_story_scenes_for_test(WORLD, id)
            .unwrap();
    }
    let (mut bot, entity, entry) = world.join(name, id).await;
    let scenes = scenes_through_barriers(&mut bot, 3).await;
    CascadeLogin {
        bot,
        entity,
        entry,
        id,
        scenes,
    }
}

impl CascadeLogin {
    /// Talks to the NPC of `template`, waits for `shown`, and checks that no other scene follows.
    async fn talk_shows(&mut self, template: u32, shown: u32) {
        let npc = self.entry.npcs().find(|npc| npc.template == template).unwrap().id;
        self.bot.interact(npc).unwrap();
        scene(&mut self.bot, shown).await;
        let seen = zone_barrier(&mut self.bot, self.entity).await;
        assert!(!seen.iter().any(is_scene), "{seen:?}");
    }
}

const CASCADE_LEVELS: &str = "[[row]]\nlevel=1\nexperience=50\n[[row]]\nlevel=2\nexperience=100\n\
                              [[row]]\nlevel=3\nexperience=100000";

/// REF-030 (Q-2224), NQS-051: `on_login` (72) gives experience and `offer_on_experience` is on, so the login's
/// cascade makes two automatic offers: the login's own (quest 50, scene 12) and the experience's (quest 51,
/// scene 13). Armed, neither scene arrives; the same chain set off later by NPC 1's talk (event 1, experience,
/// so quest 52's offer and scene 14) still sends its scene. Unarmed, both login scenes arrive.
#[tokio::test]
async fn ref_030_q2224_login_cascade_drops_the_experience_offer_scene() {
    let _timed = Timed::start("ref_030_q2224_experience");
    let content = super::quests::small_content(
        "[[event]]\nid=1\ndo=[{op='give_experience',amount=10}]\n\
         [[event]]\nid=72\ndo=[{op='give_experience',amount=10}]\n\
         [[event]]\nid=75\ndo=[{op='set_var',name='barrier',add=1}]\n\
         [[event]]\nid=80\ndo=[{op='story_scene',scene=12}]\n\
         [[event]]\nid=81\ndo=[{op='story_scene',scene=13}]\n\
         [[event]]\nid=82\ndo=[{op='story_scene',scene=14}]\n",
        "[events]\non_login=72\n[quests]\noffer_on_experience=true",
        "[[row]]\nid=50\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=8\n\
         [[row]]\nid=51\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=7\n\
         [[row]]\nid=52\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=6\n",
        "[[row]]\nquest=50\nstep=1\nvariant=0\n[[row]]\nquest=51\nstep=1\nvariant=0\n\
         [[row]]\nquest=52\nstep=1\nvariant=0\n",
    )
    .file(
        "tables/quest_scripts.toml",
        "[[row]]\nquest=50\noffer_event=80\n[[row]]\nquest=51\noffer_event=81\n[[row]]\nquest=52\noffer_event=82\n",
    )
    .file("tables/levels.toml", CASCADE_LEVELS);
    let world = World::start(content).await;

    let plain = cascade_login(&world, "PlainCascade", false).await;
    assert_eq!(plain.scenes, [12, 13]);

    let mut armed = cascade_login(&world, "ArmedCascade", true).await;
    assert_eq!(armed.scenes, [] as [u32; 0]);
    armed.talk_shows(1, 14).await;
    drop((plain, armed));
    world.end().await;
}

/// REF-030 (Q-2224), NQS-051: the login's automatic offer starts quest 60 (`auto_offer = "start"`), whose
/// `start_event` (83) completes it; the completion sets off a second automatic offer (quest 61, whose
/// `offer_event` 81 runs scene 13). Armed, the scene does not arrive; NPC 1's talk later in the session starts
/// quest 62 the same way, and the offer that sets off (quest 63, scene 14) still sends its scene.
#[tokio::test]
async fn ref_030_q2224_login_cascade_drops_the_offer_after_a_started_quest_completes() {
    let _timed = Timed::start("ref_030_q2224_start");
    let world = World::start(start_cascade_content()).await;

    let plain = cascade_login(&world, "PlainStart", false).await;
    assert_eq!(plain.scenes, [13]);

    let mut armed = cascade_login(&world, "ArmedStart", true).await;
    assert_eq!(armed.scenes, [] as [u32; 0]);
    let quests = world.saved(armed.id).await.events.quests;
    assert_eq!(quests[&60].status, cs_storage::QuestStatus::Done);
    armed.talk_shows(1, 14).await;
    drop((plain, armed));
    world.end().await;
}

/// Quest 60 starts automatically and its `start_event` (83) completes it (its step is not `auto_ready`); quest 61's popup `offer_event` (81)
/// runs scene 13. NPC 1's talk (event 1) starts quest 62, whose `start_event` (84) completes it; quest 63's
/// popup `offer_event` (82) runs scene 14. `on_login` (72) only commits a variable.
fn start_cascade_content() -> Content {
    super::quests::small_content(
        "[[event]]\nid=1\ndo=[{op='quest_start',quest=62}]\n\
         [[event]]\nid=3\ndo=[{op='story_scene',scene=21}]\n\
         [[event]]\nid=72\ndo=[{op='set_var',name='logins',add=1}]\n\
         [[event]]\nid=75\ndo=[{op='set_var',name='barrier',add=1}]\n\
         [[event]]\nid=81\ndo=[{op='story_scene',scene=13}]\n\
         [[event]]\nid=82\ndo=[{op='story_scene',scene=14}]\n\
         [[event]]\nid=83\ndo=[{op='quest_complete',quest=60}]\n\
         [[event]]\nid=84\ndo=[{op='quest_complete',quest=62}]\n",
        "[events]\non_login=72",
        "[[row]]\nid=60\ntitle='test.quest'\nauto_offer='start'\noffer_priority=8\n\
         [[row]]\nid=61\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=7\n\
         [[row]]\nid=62\ntitle='test.quest'\n\
         [[row]]\nid=63\ntitle='test.quest'\nauto_offer='popup'\noffer_priority=6\n",
        "[[row]]\nquest=60\nstep=1\nvariant=0\nauto_ready=false\n[[row]]\nquest=61\nstep=1\nvariant=0\n\
         [[row]]\nquest=62\nstep=1\nvariant=0\nauto_ready=false\n[[row]]\nquest=63\nstep=1\nvariant=0\n",
    )
    .file(
        "tables/quest_scripts.toml",
        "[[row]]\nquest=60\nstart_event=83\n[[row]]\nquest=61\noffer_event=81\n\
         [[row]]\nquest=62\nstart_event=84\n[[row]]\nquest=63\noffer_event=82\n",
    )
}

/// REF-030 (Q-2224), NQS-071: `on_login` (72) gains a level, and the level event (`on_level`, 4) runs scene 16.
/// Armed, it does not arrive; NPC 1's talk later (event 1) gains another level, whose level event still sends
/// it. Unarmed, the login's level scene arrives.
#[tokio::test]
async fn ref_030_q2224_login_cascade_drops_the_level_event_scene() {
    let _timed = Timed::start("ref_030_q2224_level");
    let content = super::quests::small_content(
        "[[event]]\nid=1\ndo=[{op='give_experience',amount=200}]\n\
         [[event]]\nid=4\ndo=[{op='story_scene',scene=16}]\n\
         [[event]]\nid=72\ndo=[{op='give_experience',amount=60}]\n\
         [[event]]\nid=75\ndo=[{op='set_var',name='barrier',add=1}]\n",
        "[events]\non_login=72\non_level=4",
        "[[row]]\nid=50\ntitle='test.quest'\n",
        "[[row]]\nquest=50\nstep=1\nvariant=0\n",
    )
    .file("tables/levels.toml", CASCADE_LEVELS);
    let world = World::start(content).await;

    let plain = cascade_login(&world, "PlainLevel", false).await;
    assert_eq!(plain.scenes, [16]);

    let mut armed = cascade_login(&world, "ArmedLevel", true).await;
    assert_eq!(armed.scenes, [] as [u32; 0]);
    assert_eq!(world.saved(armed.id).await.level, 2);
    armed.talk_shows(1, 16).await;
    assert_eq!(world.saved(armed.id).await.level, 3);
    drop((plain, armed));
    world.end().await;
}

/// REF-030 (Q-2224), NQS-024: the start cascade across a deferred write and a queue drain. With event writes
/// held, the login's `on_login` (72) write stays pending, so its automatic offer queues behind it (marked in the
/// queue), and NPC 10's talk (event 3, scene 21) queues behind that. Released, the queued offer starts and
/// completes quest 60, and the offer that sets off once that commit lands (quest 61, scene 13) queues behind
/// the talk. Armed, only the talk's scene arrives; unarmed, both do, the talk's first.
#[tokio::test]
async fn ref_030_q2224_login_cascade_stays_marked_across_held_writes_and_queued_runs() {
    let _timed = Timed::start("ref_030_q2224_held");
    let world = World::start(start_cascade_content()).await;
    let mut sessions = Vec::new();
    for (name, armed, expected) in [
        ("PlainHeld", false, &[21, 13][..]),
        ("ArmedHeld", true, &[21][..]),
    ] {
        let id = super::quests::seed_player(&world, name, 1, std::collections::BTreeMap::new()).await;
        if armed {
            world
                .server()
                .skip_login_story_scenes_for_test(WORLD, id)
                .unwrap();
        }
        world.zone(CombatTestCommand::HoldEventWrites(true)).await;
        let (mut bot, entity, entry) = world.join(name, id).await;
        let npc = entry.npcs().find(|npc| npc.template == 10).unwrap().id;
        bot.interact(npc).unwrap();
        let seen = zone_barrier(&mut bot, entity).await;
        assert!(!seen.iter().any(is_scene), "{name}: {seen:?}");
        world.zone(CombatTestCommand::HoldEventWrites(false)).await;
        assert_eq!(scenes_through_barriers(&mut bot, 3).await, expected, "{name}");
        let quests = world.saved(id).await.events.quests;
        assert_eq!(quests[&60].status, cs_storage::QuestStatus::Done, "{name}");
        sessions.push(bot);
    }
    drop(sessions);
    world.end().await;
}
