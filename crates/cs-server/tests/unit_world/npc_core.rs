//! The zone's NPC core (specs/43 §3, §6; specs/47 §5; specs/4G): template columns as the NPC
//! takes them, its state and spawn messages, statuses, taunts and lost targets.

use cs_bot::proto::{AttackKind, AttackResult, EntityAction};

use super::npc::ai;
use super::*;

/// The rule script of the NPC fight tests: plain strikes 2 hp, ranged ones (action 17) 3.
const RULES: &str = include_str!("../zone/npc_fight.luau");

/// Two skills an NPC template may name (SKS-009): a single-target strike and a heal.
const SKILLS: &str = "
[[row]]
id = 102
name = 'test.single'
aim = 'target'
affects = 'enemies'
range_mode = 'reach'
cast_time = 0.01

[[row]]
id = 104
name = 'test.heal'
aim = 'friend_or_self'
affects = 'friends'
range = 5.0
";

/// The `EntityAction`s and `AttackResult`s of `npc` among `messages`.
fn acts_of(npc: EntityId, messages: Vec<ServerMessage>) -> (Vec<EntityAction>, Vec<AttackResult>) {
    let mut actions = Vec::new();
    let mut hits = Vec::new();
    for message in messages {
        match message {
            ServerMessage::AttackResult(hit) if hit.attacker == npc => hits.push(hit),
            ServerMessage::EntityAction(action) if action.id == npc => actions.push(action),
            _ => {}
        }
    }
    (actions, hits)
}

/// SVD-002, SKS-009: `cast_time` is the casting phase of a ranged attack only for templates that
/// name no skill. A ranged template without a `cast_skill` that names only a `heal_skill`, or only
/// a `special_skill`, still acts by the interim ranged action (WLD-073), but with no casting
/// phase: the hit resolves on the tick its cast is shown, while a skill-less one waits 0.3 s.
#[tokio::test]
async fn svd_002_sks_009_cast_time_is_used_only_by_templates_without_skills() {
    let _timed = Timed::start("svd_002_sks_009");
    let ranged = "aggression = 'aggressive'\nattack_style = 'ranged'\nattack_range = 8.0\nattack_interval = 0.6\ncast_time = 0.3\nsearch_range = 7.0\nflags = ['fight_in_range']";
    let content = ai()
        .part("npc", "cast_action = 17\nranged_reach = 1.5\n")
        .rules(RULES)
        .templates(&rows(&[(1, "nation = 2"), (2, "nation = 2"), (3, "nation = 2")]))
        .combat(&rows(&[
            (1, &format!("{ranged}\nheal_skill = 104")),
            (2, &format!("{ranged}\nspecial_skill = 102")),
            (3, ranged),
        ]))
        .zone(&spawns(&[(1, 10.0, 10.0), (2, 10.0, 60.0), (3, 10.0, 110.0)]))
        .file("tables/skills.toml", SKILLS);
    let mut arena = Arena::start(
        content,
        &[
            player("Healed", 11.0, 10.0),
            player("Special", 11.0, 60.0),
            player("Plain", 11.0, 110.0),
        ],
    )
    .await;
    // Found at tick 2, fighting at 4, the cast shown at 6 (WLD-073's timeline).
    arena.tick(6).await;
    for (player, template) in [(0, 1), (1, 2)] {
        let npc = arena.npc(template).await;
        let (actions, hits) = acts_of(npc, arena.messages(player).await);
        assert_eq!(actions.len(), 1, "template {template}: {actions:?}");
        assert_eq!(
            hits.iter()
                .map(|hit| (hit.target, hit.kind, hit.damage))
                .collect::<Vec<_>>(),
            vec![(arena.ids[player], Some(AttackKind::Ranged), 3)],
            "template {template}"
        );
    }
    let plain = arena.npc(3).await;
    let (actions, hits) = acts_of(plain, arena.messages(2).await);
    assert_eq!((actions.len(), hits.len()), (1, 0));
    arena.tick(6).await;
    let (_, hits) = acts_of(plain, arena.messages(2).await);
    assert_eq!(hits.len(), 1);
    arena.stop().await;
}

/// WLD-066, WLD-067: a strike changes nothing in a dead NPC's targeting. A `passive_family` NPC
/// that a player's strike leaves alive calls its family, whose `passive` member takes the striker;
/// one that the strike kills (the rules deal template 3 its whole hp) calls no one.
#[tokio::test]
async fn wld_066_067_a_lethal_strike_calls_no_family() {
    let _timed = Timed::start("wld_066_067_lethal");
    const RULES: &str = r#"
return {
    hit_chance = function() return "normal" end,
    damage = function(attacker, target)
        local hp = if target.template.id == 3 then target.hp_max else 1
        return {hp = hp, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}
    end,
}
"#;
    let caller = |family: u16| {
        format!("aggression = 'passive_family'\nfamily = {family}\nsearch_range = 6.0\nchase_range = 10.0")
    };
    let helper = |family: u16| format!("aggression = 'passive'\nfamily = {family}");
    let content = ai()
        .part("npc", "corpse_time = 5.0\n")
        .rules(RULES)
        .templates(&rows(&[
            (1, "nation = 2"),
            (2, "nation = 2"),
            (3, "nation = 2"),
            (4, "nation = 2"),
        ]))
        .combat(&rows(&[
            (1, &caller(7)),
            (2, &helper(7)),
            (3, &caller(8)),
            (4, &helper(8)),
        ]))
        .zone(&spawns(&[
            (1, 10.0, 10.0),
            (2, 12.0, 10.0),
            (3, 10.0, 60.0),
            (4, 12.0, 60.0),
        ]));
    let arena = Arena::start(content, &[player("Near", 9.0, 10.0), player("Far", 9.0, 60.0)]).await;

    arena.strike(0, 1).await;
    assert_ne!(arena.vitals(1).await.hp, 0);
    assert_eq!(arena.brain(2).await.target, Some(arena.ids[0]));

    arena.strike(1, 3).await;
    assert_eq!(arena.vitals(3).await.hp, 0);
    assert_eq!(arena.brain(3).await.state, "dead");
    let helper = arena.brain(4).await;
    assert_eq!((helper.target, helper.state), (None, "standing"));
    arena.stop().await;
}

/// FMS-046, MSG-010: a guard whose kind's `stance` at summon is `hide` comes into play with the `hidden`
/// state bit, so its owner's `EntitySpawn` already carries it and no later `EntityState` has to
/// add it; a guard summoned at another stance spawns without it.
#[tokio::test]
async fn fms_046_msg_010_a_guard_summoned_at_hide_spawns_with_the_hidden_bit() {
    use cs_bot::proto::entity_state_bits::HIDDEN;
    let _timed = Timed::start("fms_046_hidden_spawn");
    let kinds = "[[row]]\nid = 1\nkey = 'test_lurker'\nrole = 'guard'\ntemplate = 9\nstances = ['hide', 'guard']\nstance = 'hide'\n\
                 [[row]]\nid = 2\nkey = 'test_sentry'\nrole = 'guard'\ntemplate = 9\nstances = ['guard', 'hide']\n";
    let content = ai()
        .file("tables/companion_kinds.toml", kinds)
        .templates(&rows(&[(9, "")]))
        .combat(&rows(&[(9, "aggression = 'peaceful'")]));
    let mut arena = Arena::start(
        content,
        &[player("Lurking", 10.0, 10.0), player("Watching", 40.0, 10.0)],
    )
    .await;
    // One guard for each owner.
    for (index, kind, hidden) in [(0, 1, HIDDEN), (1, 2, 0)] {
        let owner = arena.ids[index];
        arena.messages(index).await;
        let guard = match arena
            .command(Command::SummonGuard {
                owner,
                kind,
                at: [arena.entered[index].position[0] + 1.0, 0.0, 10.0],
            })
            .await
        {
            Some(Reply::Spawned(id)) => id,
            other => panic!("kind {kind}: {other:?}"),
        };
        let seen = arena.messages(index).await;
        let spawned: Vec<_> = seen
            .iter()
            .filter_map(|message| match message {
                ServerMessage::EntitySpawn(spawn) if spawn.id == guard => Some(spawn.state & HIDDEN),
                _ => None,
            })
            .collect();
        assert_eq!(spawned, [hidden], "kind {kind}: {seen:?}");
        let states: Vec<_> = seen
            .iter()
            .filter(|message| matches!(message, ServerMessage::EntityState(state) if state.id == guard))
            .collect();
        assert!(states.is_empty(), "kind {kind}: {states:?}");
    }
    arena.stop().await;
}

/// WLD-051: a square's "has players" flag counts only live players. With the NPCs' square holding
/// only a dead player, a standing NPC that is not a guard never searches, also after the refresh,
/// and leaves the live player in the next square alone.
#[tokio::test]
async fn wld_051_a_dead_player_does_not_flag_its_activity_square() {
    let _timed = Timed::start("wld_051_dead");
    let content = ai()
        .part("npc", "activity_region = 8.0\nactivity_refresh = 1.0\n")
        .templates(&rows(&[(1, "nation = 2")]))
        .combat(&rows(&[(
            1,
            "search_range = 16.0\nchase_range = 5.0\naggression = 'aggressive'",
        )]))
        .zone(&spawns(&[(1, 10.0, 10.0)]));
    // The NPC stands in square (1, 1). The live player is in square (0, 1), the dead one in (1, 1).
    let arena = Arena::start(
        content,
        &[player("Outside", 7.5, 10.0), player("Fallen", 13.0, 10.0).dead()],
    )
    .await;
    arena.tick(60).await;
    assert_eq!(arena.brain(1).await.target, None);
    arena.stop().await;
}

/// SKS-084, SKS-057: a status's mods act on an NPC: `move_speed` scales its walk, `attack_speed`
/// divides its attack interval and `cast_speed` its casting phase. Under one status of `move_speed`
/// 200 %, `attack_speed` 150 % and `cast_speed` 200 %: a path walker of `walk_speed` 1 m/s steps
/// 1 × 2 × 1.5 s = 3 m; a ranged caster of `attack_interval` 1 s and `cast_time` 0.4 s casts every
/// ⌈1 ÷ 1.5 × 20⌉ = 14 ticks and hits 0.4 ÷ 2 s = 4 ticks after each cast.
#[tokio::test]
async fn sks_084_057_a_status_scales_an_npcs_walk_attack_interval_and_casting_phase() {
    let _timed = Timed::start("sks_084_057_scales");
    let content = ai()
        .part("npc", "cast_action = 17\nranged_reach = 1.5\n")
        .templates(&rows(&[(1, "nation = 2"), (2, "nation = 2\nwalk_speed = 1.0")]))
        .combat(&rows(&[
            (
                1,
                "aggression = 'aggressive'\nattack_style = 'ranged'\nattack_range = 8.0\nattack_interval = 1.0\ncast_time = 0.4\nsearch_range = 7.0\nflags = ['fight_in_range']",
            ),
            (2, "aggression = 'peaceful'\nidle_time = 0.1"),
        ]))
        .zone(
            "
[[spawn]]
template = 1
position = [10.0, 0.0, 10.0]
heading = 0.0

[[spawn]]
template = 2
position = [10.0, 0.0, 40.0]
heading = 0.0
move = 'path_loop'
path = [[10.0, 60.0], [10.0, 40.0]]
",
        )
        .file(
            "tables/skills.toml",
            "[[row]]\nid = 201\nname = 'test.haste'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n",
        )
        .file(
            "tables/skill_effects.toml",
            "[[row]]\nskill = 201\norder = 0\nkind = 'status'\nstatus = 1\nduration = -1\nmods = [{ value = 'move_speed', add = 0, percent = 200 }, { value = 'attack_speed', add = 0, percent = 150 }, { value = 'cast_speed', add = 0, percent = 200 }]\n",
        )
        .file("tables/statuses.toml", "[[row]]\nid = 1\nkey = 'haste'\n");
    let mut arena = Arena::start(
        content,
        &[player("Target", 11.0, 10.0), player("Watcher", 11.0, 40.0)],
    )
    .await;
    let (caster, walker) = (arena.npc(1).await, arena.npc(2).await);
    arena.land_status(0, 1, caster).await;
    arena.land_status(1, 2, walker).await;
    arena.messages(0).await;
    let start = arena.brain_of(walker).await.position;
    let (mut casts, mut hits, mut step) = (Vec::new(), Vec::new(), None);
    for tick in 1..=40u32 {
        arena.tick(1).await;
        for message in arena.messages(0).await {
            match message {
                ServerMessage::EntityAction(action) if action.id == caster => casts.push(tick),
                ServerMessage::AttackResult(hit) if hit.attacker == caster => hits.push(tick),
                _ => {}
            }
        }
        if step.is_none() {
            let at = arena.brain_of(walker).await.position;
            if at != start {
                step = Some(((at[0] - start[0]).powi(2) + (at[2] - start[2]).powi(2)).sqrt());
            }
        }
    }
    let step = step.expect("the walker took no step");
    assert!((step - 3.0).abs() < 0.01, "{step}");
    assert!(casts.len() >= 2, "{casts:?}");
    assert_eq!(casts[1] - casts[0], 14, "{casts:?}");
    assert_eq!(
        hits[..2],
        [casts[0] + 4, casts[1] + 4],
        "casts {casts:?}, hits {hits:?}"
    );
    arena.stop().await;
}

/// SKS-084 with WLD-052: a status without `stunned` leaves an NPC's state as it is. An NPC
/// ordered onto a player is `attacking` with delay 0; a status landing on it then keeps it
/// `attacking` on its target (only the end of a stun stands a fainting NPC up).
#[tokio::test]
async fn sks_084_wld_052_a_status_keeps_an_attacking_npc_attacking() {
    let _timed = Timed::start("sks_084_keeps_state");
    let content = ai()
        .templates(&rows(&[(1, "nation = 2")]))
        .combat(&rows(&[(1, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(1, 10.0, 10.0)]))
        .file(
            "tables/skills.toml",
            "[[row]]\nid = 201\nname = 'test.mark'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n",
        )
        .file(
            "tables/skill_effects.toml",
            "[[row]]\nskill = 201\norder = 0\nkind = 'status'\nstatus = 1\nduration = -1\n",
        )
        .file("tables/statuses.toml", "[[row]]\nid = 1\nkey = 'mark'\nvisible = true\n");
    let mut arena = Arena::start(content, &[player("Target", 14.0, 10.0)]).await;
    let (npc, target) = (arena.npc(1).await, arena.ids[0]);
    arena
        .apply(Command::OrderNpc {
            npc,
            target,
            leash: 30.0,
        })
        .await;
    let before = arena.brain_of(npc).await;
    assert_eq!(
        (before.state, before.target, before.delay),
        ("attacking", Some(target), 0)
    );
    arena.land_status(0, 1, npc).await;
    let after = arena.brain_of(npc).await;
    assert_eq!((after.state, after.target), ("attacking", Some(target)));
    arena.stop().await;
}

/// A status-landing skill (201) on any entity, with the status table `statuses`; `effect` is the
/// effect row's tail (status 1 and its duration and mods).
fn status_content(content: Content, effect: &str, statuses: &str) -> Content {
    content
        .file(
            "tables/skills.toml",
            "[[row]]\nid = 201\nname = 'test.status'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n",
        )
        .file(
            "tables/skill_effects.toml",
            &format!("[[row]]\nskill = 201\norder = 0\nkind = 'status'\n{effect}\n"),
        )
        .file("tables/statuses.toml", statuses)
}

impl Arena {
    /// Player `player` lands skill 201 on `target` (request `seq`). The landing's `SkillEffect`
    /// may leave out a target the caster no longer sees (SKS-064), so any one ends the wait.
    async fn land_status(&mut self, player: usize, seq: u16, target: EntityId) {
        use cs_bot::proto::SkillCast;
        self.bots[player]
            .skill_cast(SkillCast {
                seq,
                skill: 201,
                target: Some(target),
                point: None,
                power: None,
                status: None,
                familiar: None,
            })
            .unwrap();
        self.wait(player, |message| match message {
            ServerMessage::SkillEffect(_) => Some(()),
            ServerMessage::SkillFailed(failure) if failure.seq == Some(seq) => panic!("{failure:?}"),
            _ => None,
        })
        .await;
    }
}

/// SKS-084, WLD-075: a stunned NPC faints and stands (delay 0) when the stun ends, at that tick,
/// not at a later think pass. With think passes 1 s apart, a 0.5 s stun's NPC is `fainting`
/// during the stun and `standing` once it has ended.
#[tokio::test]
async fn sks_084_wld_075_a_stunned_npc_stands_when_the_stun_ends() {
    let _timed = Timed::start("sks_084_stun_ends");
    let content = status_content(
        ai().part("npc", "think_interval = 1.0\n")
            .templates(&rows(&[(1, "nation = 2")]))
            .combat(&rows(&[(1, "aggression = 'peaceful'")]))
            .zone(&spawns(&[(1, 10.0, 10.0)])),
        "status = 1\nduration = 0.5",
        "[[row]]\nid = 1\nkey = 'daze'\nstates = ['stunned']\n",
    );
    let mut arena = Arena::start(content, &[player("Caster", 14.0, 10.0)]).await;
    let npc = arena.npc(1).await;
    arena.land_status(0, 1, npc).await;
    let brain = arena.brain_of(npc).await;
    assert_eq!((brain.state, brain.delay), ("fainting", 0));
    arena.tick(8).await;
    assert_eq!(arena.brain_of(npc).await.state, "fainting");
    arena.tick(4).await;
    assert_eq!(arena.brain_of(npc).await.state, "standing");
    arena.stop().await;
}

/// SKS-084 with WLD-073: only `silenced` breaks an NPC's casting phase. A status without it that
/// lands on a ranged caster between its cast (`EntityAction`) and the strike 0.3 s later leaves
/// the strike to resolve on time.
#[tokio::test]
async fn sks_084_wld_073_a_status_without_silence_keeps_an_npcs_cast() {
    let _timed = Timed::start("sks_084_cast_kept");
    let content = status_content(
        ai().part("npc", "cast_action = 17\nranged_reach = 1.5\n")
            .templates(&rows(&[(1, "nation = 2")]))
            .combat(&rows(&[(
                1,
                "aggression = 'aggressive'\nattack_style = 'ranged'\nattack_range = 8.0\nattack_interval = 2.0\ncast_time = 0.3\nsearch_range = 7.0\nflags = ['fight_in_range']",
            )]))
            .zone(&spawns(&[(1, 10.0, 10.0)])),
        "status = 1\nduration = -1",
        "[[row]]\nid = 1\nkey = 'mark'\n",
    );
    let mut arena = Arena::start(content, &[player("Target", 11.0, 10.0)]).await;
    let npc = arena.npc(1).await;
    // Found at tick 2, fighting at 4, the cast shown at 6 (WLD-073's timeline).
    arena.tick(6).await;
    let (actions, hits) = acts_of(npc, arena.messages(0).await);
    assert_eq!((actions.len(), hits.len()), (1, 0));
    arena.land_status(0, 1, npc).await;
    arena.tick(6).await;
    let (_, hits) = acts_of(npc, arena.messages(0).await);
    assert_eq!(hits.len(), 1, "{hits:?}");
    arena.stop().await;
}

/// SKS-064 with WLD-061: an NPC whose NPC target takes `stealth` loses it at the landing, before
/// its next think pass.
#[tokio::test]
async fn sks_064_wld_061_an_npc_loses_an_npc_target_that_takes_stealth_at_once() {
    let _timed = Timed::start("sks_064_npc_target");
    let content = status_content(
        ai().templates(&rows(&[(1, "nation = 2"), (2, "nation = 1")]))
            .combat(&rows(&[
                (1, "aggression = 'peaceful'"),
                (2, "aggression = 'peaceful'"),
            ]))
            .zone(&spawns(&[(1, 10.0, 10.0), (2, 12.0, 10.0)])),
        "status = 1\nduration = -1",
        "[[row]]\nid = 1\nkey = 'veil'\nstates = ['stealth']\n",
    );
    let mut arena = Arena::start(content, &[player("Caster", 14.0, 10.0)]).await;
    let (chaser, quarry) = (arena.npc(1).await, arena.npc(2).await);
    arena
        .apply(Command::OrderNpc {
            npc: chaser,
            target: quarry,
            leash: 30.0,
        })
        .await;
    assert_eq!(arena.brain_of(chaser).await.target, Some(quarry));
    arena.land_status(0, 1, quarry).await;
    assert_eq!(arena.brain_of(chaser).await.target, None);
    arena.stop().await;
}

/// SKS-064 with WLD-061: an NPC holding `detect` keeps a stealthy target inside its
/// `detect_range` (5 m), and loses it at the move that takes it out of range.
#[tokio::test]
async fn sks_064_wld_061_a_detecting_npc_loses_its_target_when_it_moves_out_of_range() {
    let _timed = Timed::start("sks_064_detect_move");
    let content = ai()
        .templates(&rows(&[(1, "nation = 2")]))
        .combat(&rows(&[(1, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(1, 10.0, 10.0)]))
        .file(
            "tables/skills.toml",
            "[[row]]\nid = 201\nname = 'test.veil'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n\n[[row]]\nid = 202\nname = 'test.sight'\naim = 'target'\naffects = 'everyone'\nrange_mode = 'unlimited'\n",
        )
        .file(
            "tables/skill_effects.toml",
            "[[row]]\nskill = 201\norder = 0\nkind = 'status'\nstatus = 1\nduration = -1\n\n[[row]]\nskill = 202\norder = 0\nkind = 'status'\nstatus = 2\nduration = -1\n",
        )
        .file(
            "tables/statuses.toml",
            "[[row]]\nid = 1\nkey = 'veil'\nstates = ['stealth']\n\n[[row]]\nid = 2\nkey = 'sight'\nstates = ['detect']\ndetect_range = 5.0\n",
        );
    let mut arena = Arena::start(content, &[player("Hider", 11.0, 10.0)]).await;
    let (npc, hider) = (arena.npc(1).await, arena.ids[0]);
    arena
        .apply(Command::OrderNpc {
            npc,
            target: hider,
            leash: 30.0,
        })
        .await;
    arena.bots[0]
        .skill_cast(cs_bot::proto::SkillCast {
            seq: 1,
            skill: 202,
            target: Some(npc),
            point: None,
            power: None,
            status: None,
            familiar: None,
        })
        .unwrap();
    arena
        .wait(0, |message| match message {
            ServerMessage::SkillEffect(_) => Some(()),
            ServerMessage::SkillFailed(failure) => panic!("{failure:?}"),
            _ => None,
        })
        .await;
    arena.land_status(0, 2, hider).await;
    assert_eq!(arena.brain_of(npc).await.target, Some(hider));
    arena.apply(Command::MoveNpc(npc, [10.0, 0.0, 30.0])).await;
    assert_eq!(arena.brain_of(npc).await.target, None);
    arena.stop().await;
}

/// WLD-061: a death makes the NPCs chasing the dead give up on it, and only them. One NPC chases
/// a player and another chases a third NPC; when the third dies, the first keeps its target.
#[tokio::test]
async fn wld_061_a_death_makes_only_the_deads_chasers_give_up() {
    let _timed = Timed::start("wld_061_death_chasers");
    let content = ai()
        .templates(&rows(&[(1, "nation = 2"), (2, "nation = 2"), (3, "nation = 1")]))
        .combat(&rows(&[
            (1, "aggression = 'peaceful'"),
            (2, "aggression = 'peaceful'"),
            (3, "aggression = 'peaceful'"),
        ]))
        .zone(&spawns(&[(1, 10.0, 10.0), (2, 20.0, 10.0), (3, 22.0, 10.0)]));
    let arena = Arena::start(content, &[player("Target", 12.0, 10.0)]).await;
    let (keeper, chaser, dead) = (arena.npc(1).await, arena.npc(2).await, arena.npc(3).await);
    let target = arena.ids[0];
    for (npc, target) in [(keeper, target), (chaser, dead)] {
        arena
            .apply(Command::OrderNpc {
                npc,
                target,
                leash: 30.0,
            })
            .await;
    }
    arena.apply(Command::Kill(dead)).await;
    assert_eq!(arena.brain_of(chaser).await.target, None);
    assert_eq!(arena.brain_of(keeper).await.target, Some(target));
    arena.stop().await;
}
