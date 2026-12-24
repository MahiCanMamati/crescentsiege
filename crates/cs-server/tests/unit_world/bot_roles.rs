//! Load bots in roles for a raid (engine #93, SRV-010): two casters that cast their skills in
//! turn and a healer that heals the party, summoned by a GM into another zone where they fight a
//! held boss and revive back to the summoned place; and a bot that spends skill points by
//! `--skill-tabs` and so can cast a skill gated by them (SKS-020, SKS-022, SKS-031, SKS-032,
//! NQS-065, WLD-097); and the bots of two processes in one party, the second joining the first's
//! with `--party-join`, its healers healing the first's bots (NQS-061, NQS-062, NQS-065). Each
//! role's walker runs with its own process's arguments, as the bots of one `load` process per
//! class do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cs_bot::ground::ReleaseGround;
use cs_bot::load::{Area, LoadArgs};
use cs_bot::party::{Party, Roster};
use cs_bot::proto::{ClientMessage, PartyCode, PartyInvite, SkillCode, SkillPointsReason};
use cs_bot::skills::{Aim, SkillBook};
use cs_bot::walk::{REPORT, Walker};
use tokio::time::timeout;

use super::bots::{load_args, strikes_of, walker};
use super::*;

/// The boss's template: 2 m body, struck from 8 m (`reach_radius`), never moving, striking back
/// from up to 16 m.
const BOSS: u32 = 1;
/// The casters' skills: at a target, at a ground point, around the caster.
const BOLT: u32 = 9101;
const BLAST: u32 = 9102;
const NOVA: u32 = 9103;
/// The healer's skills: a single heal and a group heal around the healer.
const MEND: u32 = 9201;
const CHORUS: u32 = 9202;
/// A group heal with a cast time, interrupted when the caster moves (`cancel_on_move`).
const HYMN: u32 = 9203;
/// Gated by 5 points on page 1.
const MASTER: u32 = 9301;
const HEAL_BELOW: u32 = 90;

/// Players strike for 1, the boss for 15 every 1.5 s; no regeneration.
const RULES: &str = r#"
return {
    derive_stats = function(c)
        return {hp_max = 100, mp_max = 500, attack_interval = 0.5, attack_reach = 2.0, values = {attack = 1}}
    end,
    hit_chance = function() return "normal" end,
    damage = function(attacker, target)
        local hp = 1
        if attacker.kind ~= "player" then hp = 15 end
        return {hp = hp, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}
    end,
    regen = function() return {hp = 0, mp = 0} end,
}
"#;

const SKILLS: &str = "
[[row]]
id = 9101
name = 'skill.bolt'
aim = 'target'
affects = 'enemies'
range = 12.0
cooldown = 1.0
mp_cost = 2
[[row]]
id = 9102
name = 'skill.blast'
aim = 'ground'
affects = 'enemies'
range = 12.0
cooldown = 1.0
mp_cost = 2
[[row]]
id = 9103
name = 'skill.nova'
aim = 'around_self'
affects = 'enemies'
cooldown = 1.0
mp_cost = 2
[[row]]
id = 9201
name = 'skill.mend'
aim = 'friend_or_self'
affects = 'friends'
range_mode = 'unlimited'
cooldown = 1.0
[[row]]
id = 9202
name = 'skill.chorus'
aim = 'around_self'
affects = 'friends'
cooldown = 1.0
[[row]]
id = 9203
name = 'skill.hymn'
aim = 'around_self'
affects = 'friends'
cast_time = 1.0
cooldown = 1.0
[[row]]
id = 9301
name = 'skill.master'
page = 1
required = 5
aim = 'target'
affects = 'enemies'
range = 12.0
";

const EFFECTS: &str = "
[[row]]
skill = 9101
order = 0
kind = 'spell'
hit_mode = 'always'
amount = -7
[[row]]
skill = 9102
order = 0
kind = 'spell'
hit_mode = 'always'
amount = -7
radius = 3.0
[[row]]
skill = 9103
order = 0
kind = 'spell'
hit_mode = 'always'
amount = -7
radius = 10.0
center = 'caster'
[[row]]
skill = 9201
order = 0
kind = 'spell'
amount = 40
[[row]]
skill = 9202
order = 0
kind = 'spell'
amount = 25
radius = 15.0
center = 'caster'
[[row]]
skill = 9203
order = 0
kind = 'spell'
amount = 25
radius = 15.0
center = 'caster'
[[row]]
skill = 9301
order = 0
kind = 'spell'
hit_mode = 'always'
amount = -7
";

/// The party settings, the rules and the skill tables every test here runs with.
fn base() -> Content {
    Content::new()
        .part("quests_party", "[party]\nmax_size = 8\n")
        // The invitation and vitals pacing run on the wall clock; the bots pace themselves on
        // the test's.
        .file(
            "profile/world/quests_party.toml",
            "[party]\ninvite_interval = 0.0\nvitals_interval = 0.05\n",
        )
        .rules(RULES)
        .file(
            "tables/stats.toml",
            "[[row]]\nid = 31\nkey = 'free_skill_points'\n",
        )
        // The names of the creation tables below (GST-110).
        .file("strings/en/class.toml", "'class.one' = 'One'\n")
        .file("tables/classes.toml", "[[row]]\nid = 1\nname = 'class.one'\n")
        .file(
            "tables/skill_pages.toml",
            "[[row]]\nid = 1\nkey = 'mastery'\nclasses = [1]\ncap_level = false\n",
        )
        .file("tables/skills.toml", SKILLS)
        .file("tables/skill_effects.toml", EFFECTS)
}

fn content() -> Content {
    base()
        .templates(&rows(&[(
            BOSS,
            "nation = 2\nrun_speed = 0.0\nbody_radius = 2.0\nreach_radius = 8.0",
        )]))
        .combat(&rows(&[(
            BOSS,
            "hp_max = 100000\nattack_interval = 1.5\nattack_style = 'ranged'\nattack_range = 16.0\nchase_range = 60.0",
        )]))
        // Zone 1 holds nothing to fight; zone 2, on the same ground, holds the boss.
        .zone("")
        .file(
            "zones/synthetic-second.cszsrv",
            &format!(
                "format = 1\nstart = {{ position = [4.0, 0.0, 4.0], heading = 0.0 }}\n{}",
                spawns(&[(BOSS, 64.0, 64.0)])
            ),
        )
}

/// A living level 1 character with 500 mana.
fn mage(name: &str, x: f32, z: f32) -> Player<'_> {
    let mut player = player(name, x, z);
    player.state.mp = 500;
    player
}

/// A load bot of the test: its arena player, its walker and its process's arguments.
struct Role {
    player: usize,
    walker: Walker,
    args: LoadArgs,
}

/// The bot of `player` as the load check starts it: its walker with the release's skill data,
/// its `SelfStats`, and the cooldowns and skill points it entered with.
fn role(arena: &Arena, player: usize, args: LoadArgs, book: &Arc<SkillBook>) -> Role {
    let mut walker = walker(arena, player, &args, None);
    walker.set_skill_book(book.clone());
    for message in &arena.entries[player].skill_state {
        assert_eq!(walker.apply(&args, Duration::ZERO, message.clone()), None);
    }
    Role { player, walker, args }
}

/// One report interval: every role acts and sends, the clocks move on by the interval, zones 1
/// and 2 run its ticks, and each role takes what it was sent (a dead player's through the
/// session's barrier, WLD-032). Returns what each player was sent.
async fn step(
    arena: &mut Arena,
    roles: &mut [Role],
    now: Duration,
    dead: &BTreeSet<usize>,
) -> Vec<Vec<ServerMessage>> {
    for role in roles.iter_mut() {
        role.walker.act(&role.args, now);
        for message in role.walker.take_messages() {
            arena.bots[role.player].send(message).unwrap();
        }
    }
    arena.harness.advance(REPORT).await.unwrap();
    for zone in [1, 2] {
        arena.harness.tick_zone(WORLD, zone, HZ / 10).await.unwrap();
    }
    let mut sent = Vec::new();
    for player in 0..arena.bots.len() {
        let messages = if dead.contains(&player) {
            arena.session_messages(player).await
        } else {
            arena.messages(player).await
        };
        if let Some(role) = roles.iter_mut().find(|role| role.player == player) {
            for message in messages.iter().cloned() {
                assert_eq!(
                    role.walker.apply(&role.args, now, message),
                    None,
                    "no zone change here"
                );
            }
        }
        sent.push(messages);
    }
    sent
}

/// The GM `gm` summons `name`, the role's character: the bot takes what it was sent until the
/// zone change, completes it and starts over in the new zone, as the load check does. Returns
/// the zone and point it was put at.
async fn summon(arena: &mut Arena, gm: usize, role: &mut Role, name: &str, now: Duration) -> (u16, [f32; 3]) {
    arena.gm(gm, &format!("summon {name}")).await;
    let bot = &mut arena.bots[role.player];
    let change = timeout(WATCHDOG, async {
        loop {
            let message = bot.recv().await.unwrap();
            if let Some(change) = role.walker.apply(&role.args, now, message) {
                return change;
            }
        }
    })
    .await
    .expect("no zone change after the summon");
    let entry = bot.zone_ready(change.0).await.unwrap();
    role.walker.arrive(&role.args, now, change, &entry.entities);
    if let Some(stats) = &entry.stats {
        role.walker.self_stats(stats);
    }
    for message in entry.skill_state.into_iter().chain(entry.party_events) {
        role.walker.apply(&role.args, now, message);
    }
    change
}

/// The own skill fires in what a player was sent, by skill.
fn fires(messages: &[ServerMessage], caster: EntityId) -> Vec<u32> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::SkillFire(fire) if fire.caster == caster => Some(fire.skill),
            _ => None,
        })
        .collect()
}

/// The release's skill data, read from the folder the server loaded as the load check reads it.
fn book(arena: &Arena) -> Arc<SkillBook> {
    let book = ReleaseGround::open(&arena._release.root, "live")
        .unwrap()
        .skill_book();
    let aims: Vec<(u32, Aim)> = book.iter().map(|(&id, info)| (id, info.aim)).collect();
    assert_eq!(
        aims,
        [
            (BOLT, Aim::Target),
            (BLAST, Aim::Ground),
            (NOVA, Aim::AroundSelf),
            (MEND, Aim::FriendOrSelf),
            (CHORUS, Aim::AroundSelf),
            (HYMN, Aim::AroundSelf),
            (MASTER, Aim::Target),
        ]
    );
    assert_eq!(book[&BOLT].mp_cost, 2);
    book
}

const RAIDERS: [&str; 3] = ["Caster1", "Caster2", "Mender"];

/// SRV-010, SKS-031, SKS-032, NQS-065, WLD-097 (engine #93): two caster bots (`--skill` three
/// times) and a healer bot (`--heal` twice), one party, enter zone 1 and are summoned by a GM
/// into zone 2 beside a boss it holds, then made `immortal`. Their area moves to the summoned
/// point with its half-widths; the boss's centre lies outside that area but its 8 m body reaches
/// in, and the bots strike it. Over 60 s each caster fires all three of its skills (at the boss,
/// at its position on the ground, around itself), the boss's hp drops, and the healer heals
/// every member the boss's strikes take under 90 % back above it, with heals that land on
/// members. Then a caster is killed: it revives at zone 2's start, walks back to the summoned
/// place and strikes the boss again from inside it.
#[tokio::test]
async fn srv_010_nqs_065_summoned_casters_and_a_healer_fight_a_held_boss_and_revive_back() {
    let _timed = Timed::start("srv_010_bots_raid");
    let mut players: Vec<Player<'_>> = RAIDERS
        .iter()
        .enumerate()
        .map(|(index, name)| mage(name, 14.0 + 2.0 * index as f32, 16.0))
        .collect();
    let mut overseer = player("Overseer", 54.0, 64.0).gm();
    overseer.state.zone = 2;
    players.push(overseer);
    let mut arena = Arena::start(content(), &players).await;
    let gm = 3;
    let ids = arena.ids.clone();
    arena.harness.tick_zone(WORLD, 2, 1).await.unwrap();
    let boss = match arena.command_in(2, Command::SpawnedNpc(BOSS)).await {
        Some(Reply::NpcSpawn { id, .. }) => id,
        other => panic!("{other:?}"),
    };
    let book = book(&arena);

    // One process per class, all in one party; the boss's template is their target.
    let common =
        "--bots 3 --party --revive --target-template 1 --area 8,8,24,24 --radius 3 --skill-interval 1s";
    let casters = load_args(&format!("{common} --skill {BOLT} --skill {BLAST} --skill {NOVA}"));
    let healer = load_args(&format!(
        "{common} --heal {MEND} --heal {CHORUS} --heal-below {HEAL_BELOW}"
    ));
    let plan = casters.party.clone().unwrap();
    let roster = Roster::new(3);
    let mut roles: Vec<Role> = (0..3)
        .map(|player| {
            let args = if player < 2 { &casters } else { &healer };
            let mut role = role(&arena, player, args.clone(), &book);
            let party = Party::new(
                player,
                &plan,
                roster.clone(),
                (arena.chars[player].0, RAIDERS[player]),
                Duration::ZERO,
            )
            .unwrap();
            role.walker.join_party(party);
            role
        })
        .collect();

    // The party forms in zone 1, where nothing the bots strike reaches into their area.
    let formed = |roles: &[Role]| {
        roles.iter().all(|role| {
            role.walker
                .party()
                .and_then(|party| party.formed())
                .is_some_and(|formed| formed.members.len() == 3)
        })
    };
    let mut dead = BTreeSet::new();
    let mut report = 0u32;
    while !formed(&roles) {
        report += 1;
        assert!(report < 400, "no party after {report} reports");
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for player in 0..3 {
            assert!(fires(&sent[player], ids[player]).is_empty());
        }
    }

    // The GM holds the boss in zone 2, summons the bots to itself and makes them immortal.
    arena.bots[gm].target(Some(boss)).unwrap();
    arena.messages(gm).await;
    arena.gm(gm, "hold").await;
    let mut summoned: Vec<Area> = Vec::new();
    for (role, name) in roles.iter_mut().zip(RAIDERS) {
        let (zone, [x, _, z]) = summon(&mut arena, gm, role, name, REPORT * report).await;
        assert_eq!(zone, 2);
        // The area follows the summon with its half-widths: 8 m each side of the GM's point.
        assert_eq!(
            role.walker.area,
            Area::new([x - 8.0, z - 8.0], [x + 8.0, z + 8.0])
        );
        assert!(!role.walker.area.contains([64.0, 0.0, 64.0]));
        summoned.push(role.walker.area);
        arena.gm(gm, &format!("immortal on {name}")).await;
    }
    let boss_hp = |reply: Option<Reply>| match reply {
        Some(Reply::Npc { hp, .. }) => hp,
        other => panic!("{other:?}"),
    };
    let before = boss_hp(arena.command_in(2, Command::Inspect(boss)).await);

    // 60 s of the raid.
    let mut fired: BTreeMap<usize, BTreeSet<u32>> = BTreeMap::new();
    let mut struck: BTreeSet<usize> = BTreeSet::new();
    let mut healed: BTreeMap<EntityId, u32> = BTreeMap::new();
    let mut samples: BTreeMap<usize, Vec<(u32, u32)>> = BTreeMap::new();
    let mut events: Vec<String> = Vec::new();
    let from = report;
    while report < from + 600 {
        report += 1;
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for player in 0..3 {
            fired
                .entry(player)
                .or_default()
                .extend(fires(&sent[player], ids[player]));
            if strikes_of(&sent[player], ids[player]).contains(&boss) {
                struck.insert(player);
            }
        }
        for message in &sent[2] {
            if let ServerMessage::SkillEffect(effect) = message
                && [MEND, CHORUS].contains(&effect.skill)
                && effect.caster == Some(ids[2])
            {
                for entry in effect.entries.iter().filter(|entry| entry.hp > 0) {
                    *healed.entry(entry.target).or_default() += 1;
                }
            }
        }
        if report.is_multiple_of(5) {
            for (player, &id) in ids.iter().enumerate().take(3) {
                match arena.command_in(2, Command::PlayerVitals(id)).await {
                    Some(Reply::PlayerVitals { hp, .. }) => {
                        samples.entry(player).or_default().push((report, hp));
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
        for role in &mut roles {
            events.extend(role.walker.take_tally().events);
        }
    }

    // Each caster fired all three of its skills, and the boss lost hp.
    for player in 0..2 {
        let skills = &fired[&player];
        assert!(
            [BOLT, BLAST, NOVA].iter().all(|skill| skills.contains(skill)),
            "{player}: {skills:?}"
        );
    }
    let after = boss_hp(arena.command_in(2, Command::Inspect(boss)).await);
    assert!(after < before, "{before} -> {after}");
    // Every bot struck the boss and stayed at the summoned place.
    assert_eq!(struck, (0..3).collect(), "{struck:?}");
    for (role, area) in roles.iter().zip(&summoned) {
        assert_eq!(role.walker.area, *area);
        assert!(area.contains(role.walker.position), "{:?}", role.walker.position);
    }
    // The boss's strikes took a member under the threshold, and the healer brought every such
    // member back above it (but in the last 3 s), with heals that landed on members.
    let mut dipped = 0;
    for (player, hps) in &samples {
        for (index, &(at, hp)) in hps.iter().enumerate() {
            if hp >= HEAL_BELOW || at + 30 > report {
                continue;
            }
            dipped += 1;
            assert!(
                hps[index..].iter().any(|&(_, later)| later >= HEAL_BELOW),
                "member {player} stayed under {HEAL_BELOW}: {hps:?}"
            );
        }
    }
    assert!(dipped > 0, "{samples:?}");
    assert!(
        healed.keys().any(|target| ids[..3].contains(target)),
        "{healed:?}"
    );
    // The casts are logged as the load check prints them.
    for line in [
        format!("cast {BOLT} at entity {boss}: fired"),
        "cast 9102 at (64.0, 64.0): fired".to_owned(),
        format!("cast {NOVA} at self: fired"),
    ] {
        assert!(events.contains(&line), "{line}: {events:?}");
    }

    // Caster2 is killed: revived at zone 2's start, it walks back to the summoned place and
    // strikes the boss again from inside it.
    arena.gm(gm, "kill Caster2").await;
    dead.insert(1);
    let killed_at = report;
    let mut revived = None;
    loop {
        report += 1;
        assert!(report < killed_at + 400, "revived at {revived:?}");
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for message in &sent[1] {
            if let ServerMessage::Respawn(respawn) = message {
                revived = Some((respawn.zone, respawn.position));
                dead.remove(&1);
            }
        }
        let walker = &roles[1].walker;
        if revived.is_some() && strikes_of(&sent[1], ids[1]).contains(&boss) {
            assert!(walker.area.contains(walker.position) && !walker.returning);
            break;
        }
    }
    assert_eq!(revived, Some((2, [4.0, 0.0, 4.0])));
    assert_eq!(roles[1].walker.area, summoned[1]);
    let events = roles[1].walker.take_tally().events;
    assert!(
        events
            .iter()
            .any(|line| line.contains("outside its area: walks back")),
        "{events:?}"
    );
    arena.stop().await;
}

/// SKS-020, SKS-022, SKS-031 (engine #93): a bot with `--skill-tabs 1:5` and a `--skill` gated
/// by 5 points on page 1 is refused it (`not_known`) and backs off; after a GM's `skillpoints
/// 10` it spends 5 points on page 1 (`SkillPoints { spend }`, 5 free), logs the spend, and its
/// cast of the skill fires.
#[tokio::test]
async fn sks_022_a_load_bot_spends_skill_points_and_casts_the_skill_they_open() {
    let _timed = Timed::start("srv_010_bots_skill_tabs");
    let mut players = [mage("Adept", 54.0, 64.0), player("Overseer", 50.0, 60.0).gm()];
    for player in &mut players {
        player.state.zone = 2;
    }
    let mut arena = Arena::start(content(), &players).await;
    let adept = arena.ids[0];
    arena.gm(1, "immortal on Adept").await;
    let book = book(&arena);
    let args = load_args(&format!(
        "--target-template 1 --area 46,56,62,72 --skill {MASTER} --skill-tabs 1:5 --skill-interval 1s"
    ));
    let mut roles = vec![role(&arena, 0, args, &book)];
    let dead = BTreeSet::new();
    let mut report = 0u32;
    // Unknown until the points are spent: refused, once per back-off.
    let mut refusals = 0;
    while refusals == 0 {
        report += 1;
        assert!(report < 200, "no refusal");
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        refusals += sent[0]
            .iter()
            .filter(|message| {
                matches!(message, ServerMessage::SkillFailed(failed)
                    if failed.skill == MASTER && failed.code == SkillCode::NotKnown)
            })
            .count();
        assert!(fires(&sent[0], adept).is_empty());
    }
    arena.gm(1, "skillpoints 10 Adept").await;
    let mut spent = None;
    let mut cast = false;
    while !cast {
        report += 1;
        assert!(report < 400, "spent {spent:?}");
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for message in &sent[0] {
            if let ServerMessage::SkillPoints(points) = message
                && points.reason == SkillPointsReason::Spend
            {
                spent = Some((points.free, points.pages.clone()));
            }
        }
        cast = fires(&sent[0], adept).contains(&MASTER);
    }
    let (free, pages) = spent.unwrap();
    assert_eq!(free, 5);
    assert!(
        pages.iter().any(|page| page.page == 1 && page.points == 5),
        "{pages:?}"
    );
    let tally = roles[0].walker.take_tally();
    assert!(
        tally
            .events
            .contains(&"spent 5 skill points on page 1: the page holds 5, 5 free".to_owned()),
        "{:?}",
        tally.events
    );
    assert_eq!(tally.skills[&MASTER].refused["not_known"], refusals as u64);
    assert!(tally.skills[&MASTER].fired >= 1);
    arena.stop().await;
}

/// The hp of a player of zone 1.
async fn hp_of(arena: &Arena, id: EntityId) -> u32 {
    match arena.command(Command::PlayerVitals(id)).await {
        Some(Reply::PlayerVitals { hp, .. }) => hp,
        other => panic!("{other:?}"),
    }
}

/// A peaceful monster of zone 1 that strikes only when the test says so.
const STRIKER: u32 = 2;
const CROSS: [&str; 5] = ["Lead1", "Lead2", "Mend1", "Mend2", "Stranger"];

/// SRV-010, NQS-061, NQS-062, NQS-065 (engine #93): a leading process of two bots (`--party
/// --party-invite Mend1,Mend2`) and a joining process of two healer bots (`--party-join Lead1
/// --heal`) form one party of four. Before it forms, the joining bots decline a stranger's
/// invitation, and the stranger is told so. The monster strikes the leading process's second bot
/// under the heal threshold, and a healer of the other process heals it back above.
#[tokio::test]
async fn srv_010_nqs_065_bots_of_two_processes_form_one_party_and_heal_across_it() {
    let _timed = Timed::start("srv_010_bots_cross_party");
    let content = base()
        .templates(&rows(&[(
            STRIKER,
            "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5",
        )]))
        .combat(&rows(&[(STRIKER, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(STRIKER, 30.0, 30.0)]));
    let players: Vec<Player<'_>> = CROSS
        .iter()
        .enumerate()
        .map(|(index, name)| mage(name, 14.0 + 2.0 * index as f32, 16.0))
        .collect();
    let mut arena = Arena::start(content, &players).await;
    let ids = arena.ids.clone();
    let striker = arena.npcs[&STRIKER];
    let stranger = 4;
    let book = book(&arena);

    // Two processes: the leading one invites the other's bots by name; they join it. Neither
    // strikes anything (no monster of template 7).
    let common = "--bots 2 --target-template 7 --area 10,12,26,20 --radius 3 --skill-interval 1s";
    let leading = load_args(&format!("{common} --party --party-invite Mend1,Mend2"));
    let joining = load_args(&format!(
        "{common} --party-join Lead1 --heal {MEND} --heal-below {HEAL_BELOW}"
    ));
    let rosters = [Roster::new(2), Roster::new(2)];
    let mut roles: Vec<Role> = (0..4)
        .map(|player| {
            let (args, roster) = if player < 2 {
                (&leading, &rosters[0])
            } else {
                (&joining, &rosters[1])
            };
            let mut role = role(&arena, player, args.clone(), &book);
            let party = Party::new(
                player % 2,
                args.party.as_ref().unwrap(),
                roster.clone(),
                (arena.chars[player].0, CROSS[player]),
                Duration::ZERO,
            )
            .unwrap();
            role.walker.join_party(party);
            role
        })
        .collect();

    // A stranger invites both joining bots first: each declines, and the stranger is told.
    for name in ["Mend1", "Mend2"] {
        arena.bots[stranger]
            .party_invite(PartyInvite { name: name.into() })
            .unwrap();
    }
    arena.harness.advance(REPORT).await.unwrap();
    arena.tick(HZ / 10).await;
    for role in &mut roles[2..] {
        let messages = arena.messages(role.player).await;
        assert!(
            messages.iter().any(|message| matches!(message,
                ServerMessage::PartyInvited(invited) if invited.name == "Stranger")),
            "{messages:?}"
        );
        for message in messages {
            role.walker.apply(&role.args, Duration::ZERO, message);
        }
        let answers: Vec<(u64, bool)> = role
            .walker
            .take_messages()
            .into_iter()
            .filter_map(|message| match message {
                ClientMessage::PartyAnswer(answer) => {
                    arena.bots[role.player]
                        .send(ClientMessage::PartyAnswer(answer.clone()))
                        .unwrap();
                    Some((answer.from, answer.accept))
                }
                _ => None,
            })
            .collect();
        assert_eq!(answers, [(arena.chars[stranger].0, false)]);
    }
    arena.harness.advance(REPORT).await.unwrap();
    arena.tick(HZ / 10).await;
    let refused: Vec<(String, PartyCode)> = arena
        .messages(stranger)
        .await
        .into_iter()
        .filter_map(|message| match message {
            ServerMessage::PartyRefused(refused) => Some((refused.name, refused.code)),
            _ => None,
        })
        .collect();
    assert_eq!(
        refused,
        [
            ("Mend1".to_owned(), PartyCode::Declined),
            ("Mend2".to_owned(), PartyCode::Declined)
        ]
    );

    // The party of four forms: the same party for all, every name a member.
    let everyone: BTreeSet<String> = CROSS[..4].iter().map(|name| name.to_string()).collect();
    let parties = |roles: &[Role]| -> Vec<Option<(u32, BTreeSet<String>)>> {
        roles
            .iter()
            .map(|role| {
                let formed = role.walker.party()?.formed()?;
                Some((formed.id, formed.members.values().cloned().collect()))
            })
            .collect()
    };
    let dead = BTreeSet::new();
    let mut events: Vec<String> = Vec::new();
    let mut report = 1u32;
    loop {
        let all = parties(&roles);
        if all.windows(2).all(|pair| pair[0] == pair[1])
            && all[0].as_ref().is_some_and(|(_, names)| *names == everyone)
        {
            break;
        }
        report += 1;
        assert!(report < 400, "no party of four after {report} reports: {all:?}");
        step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for role in &mut roles[2..] {
            events.extend(role.walker.take_tally().events);
        }
    }
    assert!(roles[0].walker.party().unwrap().leads());
    let joined = events
        .iter()
        .filter(|line| line.starts_with("joined party") && line.ends_with("led by Lead1"))
        .count();
    assert_eq!(joined, 2, "{events:?}");
    assert!(
        !events
            .iter()
            .any(|line| line.starts_with("accepts the party invitation of Stranger")),
        "{events:?}"
    );

    // The monster strikes Lead2 under the threshold; a healer of the other process heals it.
    let target = 1;
    arena
        .apply(Command::MoveNpc(striker, roles[target].walker.position))
        .await;
    arena.npc_strike(striker, ids[target]).await;
    let struck = hp_of(&arena, ids[target]).await;
    assert!(struck < HEAL_BELOW, "{struck}");
    let struck_at = report;
    let mut healed_by = BTreeSet::new();
    loop {
        report += 1;
        assert!(
            report < struck_at + 200,
            "Lead2 stayed under {HEAL_BELOW}; heals by {healed_by:?}"
        );
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for healer in [2, 3] {
            for message in &sent[healer] {
                if let ServerMessage::SkillEffect(effect) = message
                    && effect.skill == MEND
                    && effect.caster == Some(ids[healer])
                    && effect
                        .entries
                        .iter()
                        .any(|entry| entry.target == ids[target] && entry.hp > 0)
                {
                    healed_by.insert(healer);
                }
            }
        }
        if !healed_by.is_empty() && hp_of(&arena, ids[target]).await >= HEAL_BELOW {
            break;
        }
    }
    // Still one party of four.
    let all = parties(&roles);
    assert!(all.windows(2).all(|pair| pair[0] == pair[1]), "{all:?}");
    arena.stop().await;
}

const CHOIR: [&str; 3] = ["Hymn1", "Hymn2", "Still"];

/// SKS-035, SRV-010 (engine #93): healer bots do not move while their own cast runs. Two healer
/// bots in one party wander their area and a third stands where it was placed
/// (`--hold-position`); every 2 s the monster strikes one of them under the heal threshold. Over
/// 60 s each casts its group heal, which has a cast time and is interrupted by moving, and every
/// cast fires: no `SkillInterrupted` at all. The standing bot's position never changes.
#[tokio::test]
async fn sks_035_srv_010_healers_stand_still_while_their_group_heal_is_cast() {
    let _timed = Timed::start("sks_035_bots_cast_hold");
    let content = base()
        .templates(&rows(&[(
            STRIKER,
            "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5",
        )]))
        .combat(&rows(&[(STRIKER, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(STRIKER, 30.0, 30.0)]));
    let players: Vec<Player<'_>> = CHOIR
        .iter()
        .enumerate()
        .map(|(index, name)| mage(name, 14.0 + 2.0 * index as f32, 16.0))
        .collect();
    let mut arena = Arena::start(content, &players).await;
    let ids = arena.ids.clone();
    let striker = arena.npcs[&STRIKER];
    let book = book(&arena);

    // They wander a small area and strike nothing (no monster of template 7).
    let common = format!(
        "--target-template 7 --area 10,12,26,20 --radius 3 --skill-interval 1s --heal {HYMN} \
         --heal-below {HEAL_BELOW}"
    );
    let walking = load_args(&format!("{common} --bots 2 --party"));
    let standing = load_args(&format!("{common} --bots 1 --hold-position"));
    assert_eq!(standing.speed, 0.0);
    let roster = Roster::new(2);
    let mut roles: Vec<Role> = (0..3)
        .map(|player| {
            let args = if player < 2 { &walking } else { &standing };
            let mut role = role(&arena, player, args.clone(), &book);
            if let Some(plan) = &args.party {
                let party = Party::new(
                    player,
                    plan,
                    roster.clone(),
                    (arena.chars[player].0, CHOIR[player]),
                    Duration::ZERO,
                )
                .unwrap();
                role.walker.join_party(party);
            }
            role
        })
        .collect();
    let placed = roles[2].walker.position;

    let dead = BTreeSet::new();
    let mut fired = [0u32; 3];
    let mut interrupted = Vec::new();
    let mut walked = [false; 3];
    let start: [[f32; 3]; 3] = std::array::from_fn(|index| roles[index].walker.position);
    for report in 1..=600u32 {
        if report % 20 == 0 {
            let target = (report / 20 % 3) as usize;
            arena
                .apply(Command::MoveNpc(striker, roles[target].walker.position))
                .await;
            arena.npc_strike(striker, ids[target]).await;
        }
        let sent = step(&mut arena, &mut roles, REPORT * report, &dead).await;
        for healer in 0..3 {
            for message in &sent[healer] {
                match message {
                    ServerMessage::SkillFire(fire) if fire.caster == ids[healer] && fire.skill == HYMN => {
                        fired[healer] += 1;
                    }
                    ServerMessage::SkillInterrupted(stop) if stop.caster == ids[healer] => {
                        interrupted.push((healer, format!("{:?}", stop.reason)));
                    }
                    _ => {}
                }
            }
            walked[healer] |= load_distance(roles[healer].walker.position, start[healer]) > 0.5;
        }
        assert_eq!(roles[2].walker.position, placed, "the standing healer moved");
    }
    assert_eq!(interrupted, [], "fired {fired:?}");
    assert!(
        fired.iter().all(|&count| count >= 3),
        "group heals fired {fired:?}"
    );
    // The two walking healers did walk between their casts.
    assert_eq!(walked, [true, true, false]);
    arena.stop().await;
}

fn load_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}
