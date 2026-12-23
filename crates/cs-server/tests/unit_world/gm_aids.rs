//! The GM test aids of GM-002 (Q-1779, Q-1791): `hold` / `unhold` keep a selected NPC in its
//! place, `immortal` keeps a character's hp at 1 or more against every damage but `kill`, and
//! `weaken <percent>` scales the hp damage a selected NPC deals (T-GM-02).

use cs_bot::LeaveAnswer;
use cs_bot::proto::{AttackResult, GmResult, entity_state_bits::DEAD};

use super::npc::ai;
use super::*;

/// Every strike hits: a player's takes 1 hp from template 1 and 80 from template 4; an NPC's
/// takes 5.
const RULES: &str = r#"
return {
    hit_chance = function() return "normal" end,
    damage = function(attacker, target)
        local hp = 5
        if attacker.kind == "player" then
            hp = if target.template.id == 4 then 80 else 1
        end
        return {hp = hp, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}
    end,
}
"#;

/// A held monster's start, and the default melee reach of its 0.5 m body (3 + 0.5 m).
const POST: [f32; 3] = [10.0, 0.0, 10.0];
/// 8.5 m from [`POST`]: 5 m outside the monster's reach.
const OUT_OF_REACH: [f32; 3] = [1.5, 0.0, 10.0];
/// 1 m from [`POST`], inside its reach.
const IN_REACH: [f32; 3] = [9.0, 0.0, 10.0];

/// Two chasing monsters (templates 1 and 4) that never give a target up in these tests, the
/// second respawning 1 s after its death.
fn content() -> Content {
    let chaser = "nation = 2\nrun_speed = 2.0";
    ai().part("npc", "corpse_time = 0.0\n")
        .rules(RULES)
        .templates(&rows(&[(1, chaser), (4, chaser)]))
        .combat(&rows(&[
            (1, "chase_range = 40.0\nattack_interval = 0.5"),
            (4, "chase_range = 40.0\nattack_interval = 0.5"),
        ]))
        .zone(
            "
[[spawn]]
template = 1
position = [10.0, 0.0, 10.0]
heading = 0.0

[[spawn]]
template = 4
position = [10.0, 0.0, 16.0]
heading = 0.0
respawn = 1.0
",
        )
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[2] - b[2])
}

impl Arena {
    /// A GM command's answer.
    async fn gm_answer(&mut self, player: usize, line: &str) -> GmResult {
        self.bots[player].gm_command(line).unwrap();
        self.wait(player, |message| match message {
            ServerMessage::GmResult(result) => Some(result),
            _ => None,
        })
        .await
    }

    /// The player selects the entity (WLD-035), and the zone has taken the selection in.
    async fn select(&mut self, player: usize, entity: EntityId) {
        self.bots[player].target(Some(entity)).unwrap();
        self.messages(player).await;
        assert_eq!(self.selection(player).await.0, Some(entity));
    }

    /// The player runs along z = 10 from x = `from` to `to`, 1 m every 6 ticks (within WLD-010's
    /// bound), and stops there; everything it was sent meanwhile.
    async fn run_x(&mut self, player: usize, seq: &mut u16, from: f32, to: f32) -> Vec<ServerMessage> {
        let mut seen = Vec::new();
        let mut x = from;
        while x != to {
            x = if to > x {
                (x + 1.0).min(to)
            } else {
                (x - 1.0).max(to)
            };
            *seq += 1;
            let mode = if x == to { MoveMode::Stop } else { MoveMode::Run };
            seen.extend(self.walk(player, [x, 0.0, 10.0], *seq, mode).await);
            self.tick(6).await;
        }
        seen.extend(self.messages(player).await);
        assert!(
            !seen
                .iter()
                .any(|message| matches!(message, ServerMessage::MoveCorrection(_))),
            "{seen:?}"
        );
        seen
    }
}

fn strikes_by(messages: &[ServerMessage], attacker: EntityId) -> Vec<AttackResult> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::AttackResult(hit) if hit.attacker == attacker => Some(hit.clone()),
            _ => None,
        })
        .collect()
}

fn moves_of(messages: &[ServerMessage], entity: EntityId) -> usize {
    messages
        .iter()
        .filter(|message| matches!(message, ServerMessage::EntityMove(step) if step.id == entity))
        .count()
}

/// T-GM-02, GM-002 (Q-1779): with no NPC selected `hold` answers `ok = false`. A held monster
/// with a player 5 m outside its reach stays in place, within a few centimetres, for 30 s while
/// the player strikes it from there (it keeps the player as its target); it strikes the player
/// who steps inside its reach, still in place; it moves toward the player again after `unhold`.
/// A held monster dies as usual, and the hold ends with its death: after its respawn it chases.
#[tokio::test]
async fn t_gm_02_a_held_monster_keeps_its_place_strikes_in_reach_and_moves_after_unhold() {
    let _timed = Timed::start("t_gm_02_hold");
    let mut arena = Arena::start(
        content(),
        &[
            player("Striker", OUT_OF_REACH[0], OUT_OF_REACH[2]),
            player("Warden", 10.0, 4.0).gm(),
        ],
    )
    .await;
    let (monster, mortal, striker) = (arena.npcs[&1], arena.npcs[&4], arena.ids[0]);

    let refused = arena.gm_answer(1, "hold").await;
    assert_eq!((refused.ok, refused.text.as_str()), (false, "no selected target"));
    arena.select(1, monster).await;
    let held = arena.gm_answer(1, "hold").await;
    assert!(held.ok && held.text.starts_with("held "), "{held:?}");

    // 30 simulated seconds struck from 8.5 m: no step toward the striker.
    for _ in 0..30 {
        arena.strike(0, 1).await;
        arena.tick(HZ).await;
        let seen = arena.messages(0).await;
        assert_eq!(moves_of(&seen, monster), 0);
        let brain = arena.brain_of(monster).await;
        assert!(distance(brain.position, POST) < 0.05, "{brain:?}");
        assert_eq!(brain.target, Some(striker), "{brain:?}");
    }
    assert_eq!(arena.vitals(1).await.hp, 70);

    // The striker walks inside its reach: struck, from where it stands.
    let mut seq = 0;
    let mut fought = arena.run_x(0, &mut seq, OUT_OF_REACH[0], IN_REACH[0]).await;
    arena.tick(2 * HZ).await;
    fought.extend(arena.messages(0).await);
    let hits = strikes_by(&fought, monster);
    assert!(
        !hits.is_empty() && hits.iter().all(|hit| hit.target == striker && hit.damage == 5),
        "{hits:?}"
    );
    assert_eq!(moves_of(&fought, monster), 0);
    assert!(distance(arena.brain_of(monster).await.position, POST) < 0.05);

    // Back out of its reach, it keeps its place and its target; released, it chases.
    let away = arena.run_x(0, &mut seq, IN_REACH[0], OUT_OF_REACH[0]).await;
    arena.tick(2 * HZ).await;
    assert_eq!(moves_of(&away, monster), 0);
    let brain = arena.brain_of(monster).await;
    assert!(distance(brain.position, POST) < 0.05, "{brain:?}");
    assert_eq!(brain.target, Some(striker), "{brain:?}");
    let released = arena.gm_answer(1, "unhold").await;
    assert_eq!(
        (released.ok, released.text.replacen("released ", "held ", 1)),
        (true, held.text.clone())
    );
    arena.tick(2 * HZ).await;
    let chased = arena.brain_of(monster).await;
    assert!(
        distance(chased.position, POST) > 1.0 && distance(chased.position, OUT_OF_REACH) < 8.0,
        "{chased:?}"
    );
    assert!(moves_of(&arena.messages(0).await, monster) > 0);

    // A held monster dies of its wounds as any other.
    arena.select(1, mortal).await;
    assert!(arena.gm_answer(1, "hold").await.ok);
    arena.strike(0, 4).await;
    arena.tick(HZ).await;
    let home = arena.brain_of(mortal).await.position;
    assert_eq!(home, [10.0, 0.0, 16.0]);
    arena.strike(0, 4).await;
    assert_eq!(arena.brain_of(mortal).await.state, "dead");
    let died = arena.messages(0).await;
    assert!(died.iter().any(
        |message| matches!(message, ServerMessage::Death(death) if death.id == mortal && death.killer == Some(striker))
    ));
    // Its respawn is not held: struck from range, it chases.
    arena.tick(2 * HZ).await;
    assert_eq!(arena.brain_of(mortal).await.state, "standing");
    arena.strike(0, 4).await;
    arena.tick(2 * HZ).await;
    let free = arena.brain_of(mortal).await;
    assert!(distance(free.position, home) > 1.0, "{free:?}");
    arena.stop().await;
}

/// T-GM-02, GM-002 (Q-1779): `immortal` answers the caller's state, and with a name another
/// character's. An `immortal on` character at 1 hp struck by a monster for more than its hp
/// stays at 1 hp and alive; it still sees the strikes' damage, and the monster keeps it as its
/// target and keeps striking it. `kill` kills it. Immortal is session state: after relogging,
/// the same strike kills a character that was immortal before.
#[tokio::test]
async fn t_gm_02_an_immortal_character_keeps_1_hp_until_kill_and_not_after_relogging() {
    let _timed = Timed::start("t_gm_02_immortal");
    let mut low = player("Mortal", IN_REACH[0], IN_REACH[2]);
    low.state.hp = 1;
    let mut relogger = player("Relogger", 11.0, 10.0);
    relogger.state.hp = 1;
    let mut arena = Arena::start(content(), &[low, player("Warden", 10.0, 4.0).gm(), relogger]).await;
    let (monster, mortal) = (arena.npcs[&1], arena.ids[0]);

    for (line, answer) in [
        ("immortal", "Warden immortal off"),
        ("immortal on Mortal", "Mortal immortal on"),
        ("immortal Mortal", "Mortal immortal on"),
        ("immortal", "Warden immortal off"),
        ("immortal on Relogger", "Relogger immortal on"),
    ] {
        let result = arena.gm_answer(1, line).await;
        assert_eq!((result.ok, result.text.as_str()), (true, answer), "{line}");
    }

    // Struck, the monster fights back in reach: 5 hp a strike on 1 hp, again and again. Each
    // strike shows the 1 hp it would take, as for a mortal, and leaves that 1 hp.
    arena.strike(0, 1).await;
    arena.tick(3 * HZ).await;
    let seen = arena.messages(0).await;
    let hits = strikes_by(&seen, monster);
    assert!(hits.len() >= 3, "{hits:?}");
    assert!(
        hits.iter()
            .all(|hit| hit.target == mortal && hit.damage == 1 && hit.target_hp_pct > 0),
        "{hits:?}"
    );
    let (hp, _, state) = arena.player_vitals(0).await;
    assert_eq!((hp, state & DEAD), (1, 0));
    let brain = arena.brain_of(monster).await;
    assert_eq!((brain.state, brain.target), ("fighting", Some(mortal)));

    // `kill` is not damage: it kills.
    let killed = arena.gm_answer(1, "kill Mortal").await;
    assert!(killed.ok, "{killed:?}");
    let (hp, _, state) = arena.player_vitals(0).await;
    assert_eq!((hp, state & DEAD), (0, DEAD));

    // The same strike: kept at 1 hp while immortal, fatal after a relog.
    let relogged = arena.ids[2];
    arena.npc_strike(monster, relogged).await;
    let (hp, _, state) = arena.player_vitals(2).await;
    assert_eq!((hp, state & DEAD), (1, 0));
    arena.messages(2).await;
    assert!(matches!(
        arena.bots[2].logout().await.unwrap(),
        LeaveAnswer::Disconnected(_)
    ));
    let again = arena.enter("Relogger", 2).await;
    let result = arena.gm_answer(1, "immortal Relogger").await;
    assert_eq!(result.text, "Relogger immortal off");
    let (hp, _, _) = arena.player_vitals(again).await;
    assert_eq!(hp, 1);
    arena.npc_strike(monster, arena.ids[again]).await;
    let (hp, _, state) = arena.player_vitals(again).await;
    assert_eq!((hp, state & DEAD), (0, DEAD));
    arena.stop().await;
}

/// A striker's melee distance from a monster with a 0.5 m body: inside its 3.5 m reach and the
/// unset range's 3.5 m (Q-1781), beyond the old fixed 2 m `attack_range` and the 2.5 m chase slot.
const MELEE_DISTANCE: f32 = 2.35;

/// A passive monster without `attack_range`, GM-spawned at [`POST`], struck from
/// [`MELEE_DISTANCE`] for 20 s, held or free. Its brain at the end and its strikes.
async fn struck_without_attack_range(hold: bool) -> (EntityId, Brain, Vec<AttackResult>) {
    let content = ai()
        .rules(RULES)
        .templates(&rows(&[(9, "kind = 'monster'\nlevel = 31\nbody_radius = 0.5")]))
        .combat(&rows(&[(
            9,
            "hp_max = 710\nattack = 84\ndefence = 46\naggression = 'passive'\nchase_range = 12.0",
        )]));
    let mut arena = Arena::start(
        content,
        &[
            player("Striker", POST[0] + MELEE_DISTANCE, POST[2]),
            player("Warden", POST[0], POST[2]).gm(),
        ],
    )
    .await;
    let striker = arena.ids[0];
    assert!(arena.gm_answer(1, "spawn 9").await.ok);
    let monster = arena
        .messages(0)
        .await
        .into_iter()
        .find_map(|message| match message {
            ServerMessage::EntitySpawn(spawn) if spawn.template == 9 => Some(spawn.id),
            _ => None,
        })
        .unwrap();
    arena.npcs.insert(9, monster);
    if hold {
        arena.select(1, monster).await;
        assert!(arena.gm_answer(1, "hold").await.ok);
    }
    let mut hits = Vec::new();
    for _ in 0..20 {
        arena.strike(0, 9).await;
        arena.tick(HZ).await;
        hits.extend(strikes_by(&arena.messages(0).await, monster));
    }
    let brain = arena.brain_of(monster).await;
    arena.stop().await;
    assert!(hits.iter().all(|hit| hit.target == striker), "{hits:?}");
    (striker, brain, hits)
}

/// SVD-002, WLD-060 (Q-1781): a melee monster that leaves `attack_range` unset, struck by a player
/// from the player's own melee distance, takes the player as its target and strikes back, both
/// held (GM `hold`) and free. With the old fixed 2 m range it never struck: the striker stood
/// out of range and the chase slot (2 m gap + 0.5 m body) kept it there.
#[tokio::test]
async fn q_1781_a_monster_without_attack_range_strikes_back_held_and_free() {
    let _timed = Timed::start("q_1781_strike_back");
    for hold in [true, false] {
        let (striker, brain, hits) = struck_without_attack_range(hold).await;
        assert_eq!(brain.target, Some(striker), "hold {hold}: {brain:?}");
        assert!(hits.len() >= 5, "hold {hold}: {hits:?}");
        if hold {
            assert!(distance(brain.position, POST) < 0.05, "{brain:?}");
        }
    }
}

/// GM-002 `weaken` (Q-1791): a monster's strikes and skills deal 15 hp before any weaken and its
/// over-time skill takes 20 hp a tick (60 over 3 ticks); a player's strike takes 1 hp, or 500
/// from template 14.
const WEAKEN_RULES: &str = r#"
return {
    hit_chance = function() return "normal" end,
    damage = function(attacker, target)
        local hp = 15
        if attacker.kind == "player" then
            hp = if target.template.id == 14 then 500 else 1
        end
        return {hp = hp, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}
    end,
    skill_damage = function()
        return {hp = 15, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}
    end,
}
"#;

const WEAKEN_SKILLS: &str = "
[[row]]
id = 102
name = 'test.bolt'
aim = 'target'
affects = 'enemies'
range = 9.0
cast_time = 0.01

[[row]]
id = 105
name = 'test.blight'
aim = 'target'
affects = 'enemies'
range = 9.0
cast_time = 0.01
";

const WEAKEN_EFFECTS: &str = "
[[row]]
skill = 102
order = 0
kind = 'spell'
amount = -4

[[row]]
skill = 105
order = 0
kind = 'over_time'
status = 1
stat = 'hp'
total = -60
duration = 3
interval = 1
";

/// Monsters of nation 2 named for the answers: 11 strikes in melee, 12 casts the spell 102 every
/// 0.5 s and 13 the over-time 105 every 4 s (its 3 ticks land before the next cast replaces it)
/// from range, 14 strikes in melee. `spawns` places them.
fn weaken_content(spawns: &str) -> Content {
    let monster = |name: &str| format!("nation = 2\nname = '{name}'\nrun_speed = 2.0");
    let caster = |skill: u32, interval: f32| {
        format!(
            "attack_style = 'ranged'\nattack_range = 2.0\nattack_interval = {interval:?}\ncast_skill = {skill}\nchase_range = 40.0"
        )
    };
    ai().part("npc", "corpse_time = 0.0\n")
        .part("skills", "range_target_radius = true\n")
        .rules(WEAKEN_RULES)
        .templates(&rows(&[
            (11, &monster("monster.grimtooth")),
            (12, &monster("monster.hexwing")),
            (13, &monster("monster.rotmaw")),
            (14, &monster("monster.ashjaw")),
        ]))
        .combat(&rows(&[
            (11, "chase_range = 40.0\nattack_interval = 0.5"),
            (12, &caster(102, 0.5)),
            (13, &caster(105, 4.0)),
            (14, "chase_range = 40.0\nattack_interval = 0.5\nhp_max = 400"),
        ]))
        .file("tables/skills.toml", WEAKEN_SKILLS)
        .file("tables/skill_effects.toml", WEAKEN_EFFECTS)
        .file("tables/statuses.toml", "[[row]]\nid = 1\nkey = 'periodic'\n")
        .zone(spawns)
}

/// Every hp loss of `player` that `npc` dealt in `messages`: its strikes' damage and the hp each
/// of its skill effects (a hit or an over-time tick) took.
fn dealt(messages: &[ServerMessage], npc: EntityId, player: EntityId) -> Vec<i64> {
    messages
        .iter()
        .flat_map(|message| match message {
            ServerMessage::AttackResult(hit) if hit.attacker == npc && hit.target == player => {
                vec![i64::from(hit.damage)]
            }
            ServerMessage::SkillEffect(effect) if effect.caster == Some(npc) => effect
                .entries
                .iter()
                .filter(|entry| entry.target == player && entry.hp < 0)
                .map(|entry| -i64::from(entry.hp))
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// The weaken arena: an immortal player "Target" at [`IN_REACH`] and the GM "Warden" 6 m away
/// with `npc` selected; the monster takes the target as its own.
async fn weaken_arena(spawn: (u32, f32, f32)) -> (Arena, EntityId) {
    let mut arena = Arena::start(
        weaken_content(&spawns(&[spawn])),
        &[
            player("Target", IN_REACH[0], IN_REACH[2]),
            player("Warden", 10.0, 4.0).gm(),
        ],
    )
    .await;
    let npc = arena.npcs[&spawn.0];
    let immortal = arena.gm_answer(1, "immortal on Target").await;
    assert!(immortal.ok, "{immortal:?}");
    arena.select(1, npc).await;
    arena
        .apply(Command::OrderNpc {
            npc,
            target: arena.ids[0],
            leash: 30.0,
        })
        .await;
    (arena, npc)
}

impl Arena {
    /// `weaken <percent>` on the selected `npc`, answered with `name`; then the target's hp is
    /// refilled and `seconds` of the fight pass. What the NPC dealt the target meanwhile.
    async fn weakened(&mut self, npc: EntityId, name: &str, percent: u16, seconds: u64) -> Vec<i64> {
        let answer = self.gm_answer(1, &format!("weaken {percent}")).await;
        assert_eq!(
            (answer.ok, answer.text),
            (true, format!("{name} deals {percent}%"))
        );
        self.gm(1, "heal Target").await;
        self.messages(0).await;
        self.tick(seconds * HZ).await;
        dealt(&self.messages(0).await, npc, self.ids[0])
    }
}

/// GM-002, T-GM-02 (Q-1791): a held monster that deals 15 hp a strike to an immortal player
/// deals ⌈15 × 10 ÷ 100⌉ = 2 after `weaken 10`, the 1-hp minimum after `weaken 0`, its normal
/// 15 after `weaken 100`, and 150 after `weaken 1000` (the immortal target keeps 1 hp).
#[tokio::test]
async fn t_gm_02_q_1791_weaken_scales_a_monsters_strikes_rounding_up_to_at_least_1() {
    let _timed = Timed::start("t_gm_02_weaken_strikes");
    let (mut arena, monster) = weaken_arena((11, POST[0], POST[2])).await;
    assert!(arena.gm_answer(1, "hold").await.ok);
    for (percent, damage) in [(10, 2), (0, 1), (100, 15)] {
        let hits = arena.weakened(monster, "monster.grimtooth", percent, 2).await;
        assert!(
            hits.len() >= 2 && hits.iter().all(|&hit| hit == damage),
            "weaken {percent}: {hits:?}"
        );
    }
    let answer = arena.gm_answer(1, "weaken 1000").await;
    assert_eq!(answer.text, "monster.grimtooth deals 1000%");
    arena.gm(1, "heal Target").await;
    let (full, _, _) = arena.player_vitals(0).await;
    assert!(full > 15, "{full}");
    arena.npc_strike(monster, arena.ids[0]).await;
    let (hp, _, state) = arena.player_vitals(0).await;
    assert_eq!((hp, state & DEAD), (full.saturating_sub(150).max(1), 0));
    arena.stop().await;
}

/// GM-002 (Q-1791): `weaken` keeps a hit that would deal no damage at none; the 1-hp minimum is
/// only for hits that would deal damage. With strikes the rules make worth 0 hp, a monster under
/// `weaken 10` (and under `weaken 1000`) still deals 0.
#[tokio::test]
async fn gm_002_q_1791_weaken_leaves_a_hit_that_deals_nothing_at_nothing() {
    let _timed = Timed::start("gm_002_weaken_nothing");
    const NOTHING: &str = r#"
return {
    hit_chance = function() return "normal" end,
    damage = function() return {hp = 0, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0} end,
}
"#;
    let mut arena = Arena::start(
        weaken_content(&spawns(&[(11, POST[0], POST[2])])).rules(NOTHING),
        &[
            player("Target", IN_REACH[0], IN_REACH[2]),
            player("Warden", 10.0, 4.0).gm(),
        ],
    )
    .await;
    let (monster, target) = (arena.npcs[&11], arena.ids[0]);
    arena.select(1, monster).await;
    let (full, _, _) = arena.player_vitals(0).await;
    for percent in [10, 1000] {
        let answer = arena.gm_answer(1, &format!("weaken {percent}")).await;
        assert_eq!(answer.text, format!("monster.grimtooth deals {percent}%"));
        arena.messages(0).await;
        arena.npc_strike(monster, target).await;
        let hits: Vec<_> = arena
            .messages(0)
            .await
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::AttackResult(hit) if hit.attacker == monster => Some(hit.damage),
                _ => None,
            })
            .collect();
        assert_eq!(hits, [0], "weaken {percent}");
        assert_eq!(arena.player_vitals(0).await.0, full, "weaken {percent}");
    }
    arena.stop().await;
}

/// GM-002, T-GM-02 (Q-1791): a monster's spell that takes 15 hp from an immortal player takes 2
/// after `weaken 10`, 1 after `weaken 0`, and 15 again after `weaken 100`.
#[tokio::test]
async fn t_gm_02_q_1791_weaken_scales_a_monsters_skill_damage() {
    let _timed = Timed::start("t_gm_02_weaken_skills");
    let (mut arena, caster) = weaken_arena((12, 4.0, 10.0)).await;
    for (percent, damage) in [(10, 2), (0, 1), (100, 15)] {
        let hits = arena.weakened(caster, "monster.hexwing", percent, 2).await;
        assert!(
            hits.len() >= 2 && hits.iter().all(|&hit| hit == damage),
            "weaken {percent}: {hits:?}"
        );
    }
    arena.stop().await;
}

/// GM-002, T-GM-02 (Q-1791): the over-time ticks of a status a monster applied, 20 hp each on an
/// immortal player, take 2 after `weaken 10`, 1 after `weaken 0`, and 20 again after
/// `weaken 100`: the status keeps its source.
#[tokio::test]
async fn t_gm_02_q_1791_weaken_scales_the_damage_over_time_a_monster_applied() {
    let _timed = Timed::start("t_gm_02_weaken_over_time");
    let (mut arena, caster) = weaken_arena((13, 4.0, 10.0)).await;
    for (percent, damage) in [(10, 2), (0, 1), (100, 20)] {
        let ticks = arena.weakened(caster, "monster.rotmaw", percent, 4).await;
        assert!(
            ticks.len() >= 2 && ticks.iter().all(|&tick| tick == damage),
            "weaken {percent}: {ticks:?}"
        );
    }
    arena.stop().await;
}

/// GM-002, T-GM-02 (Q-1791): a weaken ends with its monster. A weakened zone monster that dies
/// and respawns as the same entity strikes for its normal 15 again; a weakened GM-spawned copy
/// that dies is despawned, and a new spawn of its template strikes for 15.
#[tokio::test]
async fn t_gm_02_q_1791_weaken_ends_when_the_monster_dies_or_despawns() {
    let _timed = Timed::start("t_gm_02_weaken_ends");
    let spawn = format!(
        "[[spawn]]\ntemplate = 14\nposition = [{:?}, 0.0, {:?}]\nheading = 0.0\nrespawn = 1.0\n",
        POST[0], POST[2]
    );
    let mut arena = Arena::start(
        weaken_content(&spawn),
        &[
            player("Target", IN_REACH[0], IN_REACH[2]),
            player("Warden", 10.0, 4.0).gm(),
        ],
    )
    .await;
    let (monster, target) = (arena.npcs[&14], arena.ids[0]);
    let immortal = arena.gm_answer(1, "immortal on Target").await;
    assert!(immortal.ok, "{immortal:?}");
    let struck = async |arena: &mut Arena, npc: EntityId| {
        arena.gm(1, "heal Target").await;
        let (before, _, _) = arena.player_vitals(0).await;
        arena.npc_strike(npc, target).await;
        let (after, _, _) = arena.player_vitals(0).await;
        before - after
    };

    // The zone's monster: weakened, killed, respawned as the same entity.
    arena.select(1, monster).await;
    assert_eq!(
        arena.gm_answer(1, "weaken 10").await.text,
        "monster.ashjaw deals 10%"
    );
    assert_eq!(struck(&mut arena, monster).await, 2);
    arena.gm(1, "kill").await;
    assert_eq!(arena.brain_of(monster).await.state, "dead");
    arena.tick(2 * HZ).await;
    assert_eq!(arena.brain_of(monster).await.state, "standing");
    assert_eq!(struck(&mut arena, monster).await, 15);

    // A GM-spawned copy: weakened, killed and so despawned; the next copy is not weakened.
    let copy = async |arena: &mut Arena| {
        assert!(arena.gm_answer(1, "spawn 14").await.ok);
        arena
            .messages(0)
            .await
            .into_iter()
            .find_map(|message| match message {
                ServerMessage::EntitySpawn(spawn) if spawn.template == 14 => Some(spawn.id),
                _ => None,
            })
            .unwrap()
    };
    let first = copy(&mut arena).await;
    arena.select(1, first).await;
    assert_eq!(
        arena.gm_answer(1, "weaken 10").await.text,
        "monster.ashjaw deals 10%"
    );
    assert_eq!(struck(&mut arena, first).await, 2);
    arena.gm(1, "kill").await;
    arena.tick(HZ).await;
    let second = copy(&mut arena).await;
    assert_eq!(struck(&mut arena, second).await, 15);
    arena.stop().await;
}

/// GM-002, T-GM-01 (Q-1791): `weaken` with nothing selected, or with a player selected, answers
/// `ok = false`; a value out of 0–1000 is refused at parse and changes nothing.
#[tokio::test]
async fn t_gm_01_q_1791_weaken_needs_a_selected_npc_and_a_percent_in_range() {
    let _timed = Timed::start("t_gm_01_weaken_refusals");
    let (mut arena, monster) = weaken_arena((11, POST[0], POST[2])).await;
    assert!(arena.gm_answer(1, "hold").await.ok);
    arena.bots[1].target(None).unwrap();
    arena.messages(1).await;
    let refused = arena.gm_answer(1, "weaken 10").await;
    assert_eq!((refused.ok, refused.text.as_str()), (false, "no selected target"));
    arena.select(1, arena.ids[0]).await;
    let refused = arena.gm_answer(1, "weaken 10").await;
    assert_eq!((refused.ok, refused.text.as_str()), (false, "no selected target"));
    arena.select(1, monster).await;
    for (line, reason) in [
        ("weaken 1001", "damage percent must be in 0–1000"),
        ("weaken -5", "invalid damage percent"),
        ("weaken", "invalid command arguments"),
    ] {
        let refused = arena.gm_answer(1, line).await;
        assert_eq!((refused.ok, refused.text.as_str()), (false, reason), "{line}");
    }
    // Nothing was weakened: its strikes deal 15.
    arena.gm(1, "heal Target").await;
    arena.messages(0).await;
    arena.tick(2 * HZ).await;
    let hits = dealt(&arena.messages(0).await, monster, arena.ids[0]);
    assert!(!hits.is_empty() && hits.iter().all(|&hit| hit == 15), "{hits:?}");
    arena.stop().await;
}
