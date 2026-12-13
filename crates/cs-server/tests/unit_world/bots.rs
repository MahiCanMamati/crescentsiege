//! The load check's bots (`cs_bot::walk`, SRV-010) on the in-process server: they walk a sloped
//! zone at the ground height of the server's own release (WLD-010), never repeat a step the
//! server refused and never become speed suspects (WLD-012), close into the server's reach before
//! they strike (WLD-080), strike players of the other nation in a zone that allows it, log in
//! from spread source addresses, form a party with an outside character and revive when they die
//! (engine #85, NQS-061, WLD-097), and strike a GM-spawned or very large monster.

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::{FRAC_PI_4, PI, TAU};
use std::sync::Arc;

use cs_bot::ground::{Ground, ReleaseGround};
use cs_bot::load::{Area, Command as LoadCommand, LoadArgs, distance, parse_args, spread_source};
use cs_bot::party::{Party, Roster};
use cs_bot::proto::{ClientMessage, EntityMove, MoveInput, PartyAnswer};
use cs_bot::walk::{Entered, HUNT_LIMIT, Mode, REPORT, Tally, Walker};
use cs_formats::zone::Face;

use super::*;

/// The terrain of [`Content::gradient`] rises this much per metre of x.
/// (26.6°: 10 m across a 20 m area, 2.5 times `move.height_tolerance` each side of a point).
const GRADIENT: f32 = 0.5;

fn slope(x: f32) -> f32 {
    (x + 32.0) * GRADIENT
}

pub(super) fn load_args(extra: &str) -> LoadArgs {
    let line = format!("--addr 127.0.0.1:1 --realm {REALM} --pin A {extra}");
    match parse_args(line.split_whitespace().map(str::to_owned)).unwrap() {
        LoadCommand::Run(args) => *args,
        other => panic!("{other:?}"),
    }
}

/// A walker for the arena's player `player`, as the load check starts one: with the zone's
/// initial snapshot and the `SelfStats` that came with it.
pub(super) fn walker(
    arena: &Arena,
    player: usize,
    args: &LoadArgs,
    ground: Option<Arc<dyn Ground>>,
) -> Walker {
    let entered = Entered::of(&arena.entered[player]);
    let entities = &arena.entries[player].entities;
    let mut walker = Walker::new(
        player,
        args,
        (entered, entities),
        player as u64 + 1,
        Duration::ZERO,
        ground,
    );
    if let Some(stats) = &arena.entries[player].stats {
        walker.self_stats(stats);
    }
    walker
}

/// One report interval of every walker against the arena: each acts and sends, the clocks move on
/// by the interval (so the token buckets refill as they would, LIM-011), the zone runs the
/// interval's ticks, and each walker takes what it was sent. Returns what each player was sent.
async fn step(
    arena: &mut Arena,
    walkers: &mut [(usize, Walker)],
    args: &LoadArgs,
    now: Duration,
) -> Vec<Vec<ServerMessage>> {
    step_sending(arena, walkers, args, now).await.1
}

/// As [`step`], also returning the moves each player sent.
async fn step_sending(
    arena: &mut Arena,
    walkers: &mut [(usize, Walker)],
    args: &LoadArgs,
    now: Duration,
) -> (Vec<Vec<MoveInput>>, Vec<Vec<ServerMessage>>) {
    step_with(arena, walkers, args, now, &BTreeSet::new()).await
}

/// As [`step_sending`], taking the messages of the `dead` players through the session's barrier:
/// the zone answers no `TargetHpRequest` of a dead player (WLD-032).
async fn step_with(
    arena: &mut Arena,
    walkers: &mut [(usize, Walker)],
    args: &LoadArgs,
    now: Duration,
    dead: &BTreeSet<usize>,
) -> (Vec<Vec<MoveInput>>, Vec<Vec<ServerMessage>>) {
    let mut moves = vec![Vec::new(); arena.bots.len()];
    for (player, walker) in walkers.iter_mut() {
        walker.act(args, now);
        for message in walker.take_messages() {
            if let ClientMessage::MoveInput(input) = &message {
                moves[*player].push(input.clone());
            }
            arena.bots[*player].send(message).unwrap();
        }
    }
    arena.harness.advance(REPORT).await.unwrap();
    arena.tick(HZ / 10).await;
    let mut sent = Vec::new();
    for player in 0..arena.bots.len() {
        let messages = if dead.contains(&player) {
            arena.session_messages(player).await
        } else {
            arena.messages(player).await
        };
        if let Some((_, walker)) = walkers.iter_mut().find(|(of, _)| *of == player) {
            for message in messages.iter().cloned() {
                assert_eq!(walker.apply(args, now, message), None, "no zone change here");
            }
            // Answers to what the walker sent here (a trade, say) go with the next step.
        }
        sent.push(messages);
    }
    (moves, sent)
}

fn add(total: &mut Tally, tally: Tally) {
    total.moves += tally.moves;
    total.corrections += tally.corrections;
    total.attacks += tally.attacks;
    total.strikes += tally.strikes;
    total.player_strikes += tally.player_strikes;
    total.errors.extend(tally.errors);
}

/// WLD-010, SRV-010 (engine #79): load bots walking a 20 m area of a zone whose ground rises 10 m
/// across it report the ground height of the server's own release at every step, so fewer than
/// 1% of their moves are corrected, and a player watching sees them at ground height. A bot that
/// keeps its entry height and walks up the same slope is corrected for many of its moves.
#[tokio::test]
async fn srv_010_wld_010_load_bots_walk_sloped_ground_at_its_height() {
    let _timed = Timed::start("srv_010_bots_slope");
    let content = Content::new().gradient(GRADIENT);
    let at = |name, x: f32, z: f32| {
        let mut player = player(name, x, z);
        player.state.position[1] = slope(x);
        player
    };
    let mut arena = Arena::start(
        content,
        &[
            at("Walker1", 32.0, 32.0),
            at("Walker2", 36.0, 34.0),
            at("Walker3", 40.0, 40.0),
            at("Walker4", 44.0, 38.0),
            at("Flatfoot", 35.0, 44.0),
            at("Watcher", 34.0, 30.0),
        ],
    )
    .await;
    // The ground the bots walk at, read from the release folder the server loaded.
    let ground: Arc<dyn Ground> = Arc::new(ReleaseGround::open(&arena._release.root, "live").unwrap());
    let args = load_args("--area 25,25,45,45");
    let mut walkers: Vec<(usize, Walker)> = (0..4)
        .map(|player| (player, walker(&arena, player, &args, Some(ground.clone()))))
        .collect();
    // The control: the same bot without the release keeps the height it was placed at. Above
    // the ground the server takes it as falling (ZON-102), so it walks uphill.
    let mut control = walker(&arena, 4, &args, None);
    control.area = Area::new([40.0, 25.0], [60.0, 45.0]);
    control.mode = Mode::Wander([50.0, 0.0, 35.0]);
    walkers.push((4, control));
    let walker_ids: Vec<EntityId> = arena.ids[..4].to_vec();
    let watcher = 5;

    let mut seen_moves = Vec::new();
    for report in 1..=200u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        seen_moves.extend(sent[watcher].iter().filter_map(|message| match message {
            ServerMessage::EntityMove(moved) if walker_ids.contains(&moved.id) => Some(moved.clone()),
            _ => None,
        }));
    }

    let mut grounded = Tally::default();
    for (_, walker) in &mut walkers[..4] {
        add(&mut grounded, walker.take_tally());
    }
    let control = walkers[4].1.take_tally();
    assert!(grounded.moves >= 700, "{grounded:?}");
    assert!(
        grounded.corrections * 100 < grounded.moves,
        "{} of {} moves corrected",
        grounded.corrections,
        grounded.moves
    );
    assert!(grounded.errors.is_empty(), "{:?}", grounded.errors);
    // The walk spans the slope's height, not one level.
    let heights: Vec<f32> = seen_moves.iter().map(|moved| moved.position[1]).collect();
    let (low, high) = heights
        .iter()
        .fold((f32::MAX, f32::MIN), |(low, high), &y| (low.min(y), high.max(y)));
    assert!(high - low > 6.0, "{low} .. {high}");
    // The watcher sees every bot at ground height.
    assert!(seen_moves.len() > 100, "{}", seen_moves.len());
    for EntityMove {
        id,
        position: [x, y, z],
        ..
    } in &seen_moves
    {
        assert!((y - slope(*x)).abs() < 0.01, "{id} at ({x}, {y}, {z})");
    }
    // Without the ground the same walk is refused wherever the height is off by more than the
    // height tolerance.
    assert!(control.corrections * 10 > control.moves, "{control:?}");
    arena.stop().await;
}

/// SRV-010 (engine #79), WAR-006: with `--targets players`, load bots of the two nations in a zone
/// that lets the nations strike one another close on each other and record `AttackResult`s on
/// players, and never strike a player of their own nation.
#[tokio::test]
async fn srv_010_player_targets_strike_the_other_nation_in_a_war_zone() {
    let _timed = Timed::start("srv_010_bots_war");
    let zones = String::from_utf8(
        cs_testdata::build_files()
            .unwrap()
            .remove("tables/zones.toml")
            .unwrap(),
    )
    .unwrap()
    .replace("id = 1", "id = 1\nhostility = 1");
    let content = Content::new()
        .file(
            "tables/hostility.toml",
            "[[row]]\nid = 1\nplayers = 'other_nation'\n",
        )
        .file("tables/zones.toml", &zones)
        .rules(
            r#"
return {
    hit_chance = function() return "normal" end,
    damage = function() return {hp = 1, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0} end,
    regen = function() return {hp = 0, mp = 0} end,
}
"#,
        );
    let mut arena = Arena::start(
        content,
        &[
            player("North1", 30.0, 30.0),
            player("North2", 31.0, 34.0),
            player("South1", 35.0, 31.0).nation(2),
            player("South2", 34.0, 35.0).nation(2),
        ],
    )
    .await;
    let args = load_args("--targets players --area 28,28,38,38 --reach 1.5");
    let nations = [1, 1, 2, 2];
    let mut walkers: Vec<(usize, Walker)> = (0..4)
        .map(|player| (player, walker(&arena, player, &args, None)))
        .collect();
    let ids = arena.ids.clone();
    let mut strikes: Vec<(EntityId, EntityId)> = Vec::new();
    for report in 1..=300u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        for (player, messages) in sent.iter().enumerate() {
            strikes.extend(messages.iter().filter_map(|message| match message {
                ServerMessage::AttackResult(result) if result.attacker == ids[player] => {
                    Some((result.attacker, result.target))
                }
                _ => None,
            }));
        }
        let striking: std::collections::BTreeSet<_> = strikes.iter().map(|(attacker, _)| *attacker).collect();
        if striking.len() == 4 && report >= 100 {
            break;
        }
    }
    let nation = |id: EntityId| nations[ids.iter().position(|&of| of == id).unwrap()];
    // Every bot struck, and only players of the other nation.
    for &id in &ids {
        assert!(
            strikes.iter().any(|&(attacker, _)| attacker == id),
            "{id}: {strikes:?}"
        );
    }
    assert!(
        strikes
            .iter()
            .all(|&(attacker, target)| ids.contains(&target) && nation(attacker) != nation(target)),
        "{strikes:?}"
    );
    let mut total = Tally::default();
    for (_, walker) in &mut walkers {
        add(&mut total, walker.take_tally());
    }
    assert_eq!(total.player_strikes, total.strikes, "{total:?}");
    assert!(total.player_strikes >= 4, "{total:?}");
    arena.stop().await;
}

/// SRV-010 (engine #79): two load runs on one host, the second from `--spread-offset 3`, connect
/// each bot from its own loopback source, so a server that allows two connections per address
/// lets all six bots of both runs into the world at once.
#[tokio::test]
async fn srv_010_two_load_runs_with_spread_offsets_both_log_in() {
    let _timed = Timed::start("srv_010_bots_spread");
    let names = ["RunA1", "RunA2", "RunA3", "RunB1", "RunB2", "RunB3"];
    let players: Vec<Player<'_>> = names.iter().map(|name| player(name, 10.0, 10.0)).collect();
    let mut arena = Arena::seeded(Content::new(), &players, |config| {
        config.limits.max_connections_per_ip = 2;
    })
    .await;
    let first = load_args("--bots 3");
    let second = load_args("--bots 3 --spread-offset 3");
    let mut sources = Vec::new();
    for (run, args) in [&first, &second].into_iter().enumerate() {
        for bot in 0..args.bots {
            let source = spread_source(args.spread_offset, bot);
            sources.push(source);
            let character = run * 3 + bot;
            arena.enter_from(names[character], character, source).await;
        }
    }
    sources.sort();
    sources.dedup();
    assert_eq!(sources.len(), 6);
    assert_eq!(arena.ids.len(), 6);
    // Every bot of both runs is in the world and answered.
    for player in 0..6 {
        arena.messages(player).await;
    }
    arena.stop().await;
}

/// A wall from (x1, z1) to (x2, z2) on the ground, from 10 m below it to 40 m above, as two faces
/// whose front side faces the direction `facing` on x and z: the server refuses a move through it
/// from that side (ZON-102's front test) and lets one through from behind.
fn wall([x1, z1]: [f32; 2], [x2, z2]: [f32; 2], facing: [f32; 2]) -> [Face; 2] {
    let corners = [[x1, -10.0, z1], [x2, -10.0, z2], [x2, 40.0, z2], [x1, 40.0, z1]];
    let face = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| {
        let (u, v) = (
            [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
            [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
        );
        // The winding normal (b − a) × (c − a) points to the front.
        let normal = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let front = normal[0] * facing[0] + normal[2] * facing[1] >= 0.0;
        Face {
            vertices: if front { [a, b, c] } else { [a, c, b] },
            wall: true,
            arrival: false,
        }
    };
    [
        face(corners[0], corners[1], corners[2]),
        face(corners[0], corners[2], corners[3]),
    ]
}

/// The angle between two headings, 0 to π.
fn turn(a: f32, b: f32) -> f32 {
    ((a - b + PI).rem_euclid(TAU) - PI).abs()
}

/// The longest run of corrections in a row that stay within 1 m of the run's first.
fn longest_run_at_one_point(corrections: &[[f32; 3]]) -> usize {
    let mut longest = 0;
    let mut run: Option<([f32; 3], usize)> = None;
    for &at in corrections {
        run = match run {
            Some((first, count)) if distance(first, at) <= 1.0 => Some((first, count + 1)),
            _ => Some((at, 1)),
        };
        longest = longest.max(run.map_or(0, |(_, count)| count));
    }
    longest
}

/// WLD-010, WLD-012, ZON-102, SRV-010 (engine #79): load bots wander a 20 m area around a pocket
/// whose four walls face inwards, so the server lets a character walk in and refuses every step
/// out (the trap that held every bot of a real run at one spot, each step refused once a second).
/// For 200 simulated seconds, bots that test their steps as the server does are corrected for
/// under 1% of their moves and never more than twice in a row within a metre; two bots that walk
/// without the release, and learn of the walls from corrections, never send a step again from
/// within a metre of a refused one in about its direction (within 45°). With `move.suspect_kick`
/// on, the server would close a suspect's connection; every bot stays in.
#[tokio::test]
async fn srv_010_wld_010_load_bots_never_repeat_a_refused_step_or_become_speed_suspects() {
    let _timed = Timed::start("srv_010_bots_pocket");
    let inward = [
        wall([12.0, 12.0], [12.0, 20.0], [1.0, 0.0]),
        wall([20.0, 12.0], [20.0, 20.0], [-1.0, 0.0]),
        wall([12.0, 12.0], [20.0, 12.0], [0.0, 1.0]),
        wall([12.0, 20.0], [20.0, 20.0], [0.0, -1.0]),
    ];
    let content = Content::new()
        .faces(inward.into_iter().flatten().collect())
        // No warps: the bots stay in the zone.
        .zone("")
        .part("move", "suspect_kick = true\n");
    let mut arena = Arena::start(
        content,
        &[
            player("Tester1", 8.0, 8.0),
            player("Tester2", 24.0, 8.0),
            player("Tester3", 8.0, 24.0),
            player("Tester4", 24.0, 24.0),
            player("Blind1", 16.0, 7.0),
            player("Blind2", 16.0, 25.0),
        ],
    )
    .await;
    let ground: Arc<dyn Ground> = Arc::new(ReleaseGround::open(&arena._release.root, "live").unwrap());
    let args = load_args("--area 6,6,26,26");
    let mut walkers: Vec<(usize, Walker)> = (0..6)
        .map(|player| {
            let ground = (player < 4).then(|| ground.clone());
            (player, walker(&arena, player, &args, ground))
        })
        .collect();
    // Every correction each bot got and, of the steps it sent after it had learned of the
    // previous correction (a step in flight when one comes is corrected too), where each was
    // refused and its heading.
    let mut corrections: Vec<Vec<[f32; 3]>> = vec![Vec::new(); 6];
    let mut known: Vec<Vec<([f32; 3], f32)>> = vec![Vec::new(); 6];
    let mut headings: Vec<BTreeMap<u16, f32>> = vec![BTreeMap::new(); 6];
    let mut sent_seq = [0u16; 6];
    let mut known_through: [Option<u16>; 6] = [None; 6];
    let mut inside = [false; 6];
    let mut tallies = vec![Tally::default(); 6];
    for report in 1..=2000u32 {
        let (moves, sent) = step_sending(&mut arena, &mut walkers, &args, REPORT * report).await;
        for (player, messages) in sent.iter().enumerate() {
            for input in &moves[player] {
                headings[player].insert(input.seq, input.heading);
                sent_seq[player] = input.seq;
            }
            for message in messages {
                let ServerMessage::MoveCorrection(correction) = message else {
                    continue;
                };
                corrections[player].push(correction.position);
                let in_flight = known_through[player]
                    .is_some_and(|through| correction.seq.wrapping_sub(through).wrapping_sub(1) >= 32767);
                if !in_flight {
                    known[player].push((correction.position, headings[player][&correction.seq]));
                    known_through[player] = Some(sent_seq[player]);
                }
            }
        }
        for (player, walker) in &mut walkers {
            let [x, _, z] = walker.position;
            inside[*player] |= (12.0..20.0).contains(&x) && (12.0..20.0).contains(&z);
            add(&mut tallies[*player], walker.take_tally());
        }
    }
    for (player, tally) in tallies.iter().enumerate() {
        assert!(tally.errors.is_empty(), "bot {player}: {:?}", tally.errors);
        assert!(tally.moves > 500, "bot {player}: {tally:?}");
        // Without the release a bot learns of a wall from a correction: once it knows of a
        // refused step it never sends another from within a metre in about the same direction.
        let mut run: Option<([f32; 3], Vec<f32>)> = None;
        for &(at, heading) in &known[player] {
            match &mut run {
                Some((first, refused)) if distance(*first, at) <= 1.0 => {
                    assert!(
                        refused.iter().all(|&before| turn(before, heading) > FRAC_PI_4),
                        "bot {player}: {heading} at {at:?} after {refused:?}: {:?}",
                        known[player]
                    );
                    refused.push(heading);
                }
                _ => run = Some((at, vec![heading])),
            }
        }
    }
    for (player, tally) in tallies[..4].iter().enumerate() {
        // Testing its steps as the server does, a bot is corrected for under 1% of its moves and
        // never more than twice in a row at one point, the steps in flight included.
        assert!(
            tally.corrections * 100 < tally.moves,
            "bot {player}: {} of {} moves corrected",
            tally.corrections,
            tally.moves
        );
        let longest = longest_run_at_one_point(&corrections[player]);
        assert!(
            longest <= 2,
            "bot {player}: {longest} in a row: {:?}",
            corrections[player]
        );
    }
    // The pocket held bots: walking in is allowed.
    assert!(inside.iter().any(|&inside| inside), "{inside:?}");
    // Every bot is still in the world: none was kicked as a suspect.
    for player in 0..6 {
        arena.bots[player].target_hp(arena.ids[player]).unwrap();
        arena.messages(player).await;
    }
    arena.stop().await;
}

/// WLD-080, INP-064 (Q-1753, engine #79): a melee bot 2.3 m from a still monster of radius 0.5,
/// with an attack reach of 1 from `SelfStats` (its `--reach 2.5` as a centre distance would
/// stand it there, where the server pauses every swing out of reach), closes in to the server's
/// reach and records its own `AttackResult`s.
#[tokio::test]
async fn srv_010_wld_080_a_melee_bot_closes_into_the_servers_reach_and_strikes() {
    let _timed = Timed::start("srv_010_bots_melee");
    let content = Content::new()
        .part(
            "combat",
            "radius_share = 0.5\nplayer_radius = 0.5\nreach_slack = 0.0\n",
        )
        .rules(
            r#"
return {
    derive_stats = function(c)
        return {hp_max = 100, mp_max = 50, attack_interval = 0.5, attack_reach = 1.0, values = {attack = 1}}
    end,
    hit_chance = function() return "normal" end,
    damage = function() return {hp = 0, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0} end,
    regen = function() return {hp = 0, mp = 0} end,
}
"#,
        )
        .templates(&rows(&[(1, "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5")]))
        .combat(&rows(&[(1, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(1, 12.3, 10.0)]));
    let mut arena = Arena::start(content, &[player("Melee", 10.0, 10.0)]).await;
    let monster = arena.npcs[&1];
    let args = load_args("--area 5,5,20,20 --reach 2.5");
    let mut melee = walker(&arena, 0, &args, None);
    assert_eq!(melee.attack_reach(&args), 1.0);
    assert_eq!(melee.seen[&monster].radius, Some(0.5));
    melee.mode = Mode::Hunt {
        target: monster,
        until: HUNT_LIMIT,
    };
    let mut walkers = vec![(0, melee)];
    let mut strikes = 0;
    for report in 1..=40u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        strikes += sent[0]
            .iter()
            .filter(|message| {
                matches!(message, ServerMessage::AttackResult(result)
                    if result.attacker == arena.ids[0] && result.target == monster)
            })
            .count();
    }
    let walker = &mut walkers[0].1;
    let gap = distance(walker.position, [12.3, 0.0, 10.0]);
    assert!(gap <= 1.25 + 1e-3, "stopped {gap} m from the monster's centre");
    assert!(strikes >= 3, "{strikes} strikes");
    let tally = walker.take_tally();
    assert_eq!(tally.strikes as usize, strikes, "{tally:?}");
    assert_eq!(tally.corrections, 0, "{tally:?}");
    arena.stop().await;
}

/// The rules of the strike tests: every strike lands for no damage, so nothing dies of it, and
/// players strike at `reach` every half second.
fn strike_rules(reach: f32) -> String {
    format!(
        r#"
return {{
    derive_stats = function(c)
        return {{hp_max = 100, mp_max = 50, attack_interval = 0.5, attack_reach = {reach:?}, values = {{attack = 1}}}}
    end,
    hit_chance = function() return "normal" end,
    damage = function() return {{hp = 0, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0}} end,
    regen = function() return {{hp = 0, mp = 0}} end,
}}
"#
    )
}

/// The own strikes of `player` in what it was sent, by target.
pub(super) fn strikes_of(messages: &[ServerMessage], attacker: EntityId) -> Vec<EntityId> {
    messages
        .iter()
        .filter_map(|message| match message {
            ServerMessage::AttackResult(result) if result.attacker == attacker => Some(result.target),
            _ => None,
        })
        .collect()
}

const RAIDERS: [&str; 6] = ["Raider1", "Raider2", "Raider3", "Raider4", "Raider5", "Raider6"];

/// SRV-010, NQS-061, NQS-062, WLD-097 (engine #85): six load bots of one process with `--party
/// --party-invite Overseer --revive` form one party: the first bot invites the other five and the
/// GM `Overseer`, who accepts 3 s after its invitation and then holds every bot as a member with
/// its hit points. Two bots, the leader among them, are killed: the party stays formed with all
/// seven members throughout, no one is removed, and each killed bot asks to respawn, is revived
/// at the zone's start outside its area, walks back into the area and strikes the monster again.
#[tokio::test]
async fn srv_010_nqs_061_wld_097_load_bots_form_a_party_with_an_outside_character_and_revive() {
    let _timed = Timed::start("srv_010_bots_party");
    let content = Content::new()
        .part("quests_party", "[party]\nmax_size = 8\n")
        // The invitation pacing runs on the wall clock; the bots pace themselves on the test's.
        .file(
            "profile/world/quests_party.toml",
            "[party]\ninvite_interval = 0.0\n",
        )
        .rules(&strike_rules(1.0))
        .templates(&rows(&[(1, "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5")]))
        .combat(&rows(&[(1, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(1, 30.0, 30.0)]));
    let mut players: Vec<Player<'_>> = RAIDERS
        .iter()
        .enumerate()
        .map(|(index, name)| player(name, 26.0 + index as f32, 27.0))
        .collect();
    players.push(player("Overseer", 30.0, 25.0).gm());
    let mut arena = Arena::start(content, &players).await;
    let overseer = 6;
    let ids = arena.ids.clone();
    let monster = arena.npcs[&1];
    let args = load_args("--bots 6 --area 24,24,36,36 --party --party-invite Overseer --revive");
    let plan = args.party.clone().unwrap();
    assert_eq!(plan.parties().first(), Some(&(0..6)));
    assert_eq!(plan.parties().len(), 1);
    let roster = Roster::new(6);
    let mut walkers: Vec<(usize, Walker)> = (0..6)
        .map(|player| {
            let mut walker = walker(&arena, player, &args, None);
            let party = Party::new(
                player,
                &plan,
                roster.clone(),
                (arena.chars[player].0, RAIDERS[player]),
                Duration::ZERO,
            )
            .unwrap();
            walker.join_party(party);
            (player, walker)
        })
        .collect();
    let members = |walkers: &[(usize, Walker)]| -> Vec<Option<(u32, BTreeSet<String>)>> {
        walkers
            .iter()
            .map(|(_, walker)| {
                let formed = walker.party()?.formed()?;
                Some((formed.id, formed.members.values().cloned().collect()))
            })
            .collect()
    };
    let everyone: BTreeSet<String> = RAIDERS
        .iter()
        .chain(&["Overseer"])
        .map(|name| name.to_string())
        .collect();
    let formed = |walkers: &[(usize, Walker)]| {
        let all = members(walkers);
        all.iter()
            .all(|party| party.as_ref().is_some_and(|(_, names)| *names == everyone))
            && all.windows(2).all(|pair| pair[0] == pair[1])
    };
    // What the outside character and the bots were sent of their parties.
    let mut overseer_saw: Vec<ServerMessage> = Vec::new();
    let mut ended: Vec<ServerMessage> = Vec::new();
    let mut track = |sent: &[Vec<ServerMessage>], overseer_saw: &mut Vec<ServerMessage>| {
        overseer_saw.extend(sent[overseer].iter().cloned());
        ended.extend(
            sent.iter()
                .flatten()
                .filter(|message| {
                    matches!(
                        message,
                        ServerMessage::PartyRemoved(_) | ServerMessage::PartyDisbanded(_)
                    )
                })
                .cloned(),
        );
    };

    // The party forms; the outside character answers 3 s after its invitation came.
    let mut report = 0u32;
    let mut invited: Option<(u32, u64)> = None;
    let mut answered = false;
    let dead = BTreeSet::new();
    while !formed(&walkers) {
        report += 1;
        assert!(
            report < 400,
            "no party after {report} reports: {:?}",
            members(&walkers)
        );
        let (_, sent) = step_with(&mut arena, &mut walkers, &args, REPORT * report, &dead).await;
        track(&sent, &mut overseer_saw);
        for message in &sent[overseer] {
            if let ServerMessage::PartyInvited(invitation) = message {
                assert_eq!(invitation.name, "Raider1");
                invited.get_or_insert((report, invitation.from));
            }
        }
        if let Some((at, from)) = invited.filter(|&(at, _)| !answered && report >= at + 30) {
            arena.bots[overseer]
                .party_answer(PartyAnswer {
                    from,
                    accept: true,
                    blocked: false,
                })
                .unwrap();
            answered = true;
            assert!(at >= 1);
        }
    }
    assert!(answered);
    // The outside character holds every bot as a member, with its hit points.
    assert!(
        overseer_saw
            .iter()
            .any(|message| matches!(message, ServerMessage::PartyInfo(_)))
    );
    let seen_members: BTreeMap<String, u32> = overseer_saw
        .iter()
        .filter_map(|message| match message {
            ServerMessage::PartyMember(member) => Some((member.member.name.clone(), member.member.hp_max)),
            _ => None,
        })
        .collect();
    for name in RAIDERS {
        assert_eq!(seen_members.get(name), Some(&100), "{seen_members:?}");
    }
    assert!(walkers[0].1.party().unwrap().leads());

    // Two bots die, the leader among them.
    let killed = [0, 3];
    let mut dead: BTreeSet<usize> = killed.into_iter().collect();
    for player in killed {
        arena.apply(Command::Kill(ids[player])).await;
    }
    let mut revived: BTreeMap<usize, [f32; 3]> = BTreeMap::new();
    let mut struck_again: BTreeSet<usize> = BTreeSet::new();
    let killed_at = report;
    while struck_again.len() < killed.len() {
        report += 1;
        assert!(
            report < killed_at + 400,
            "revived {revived:?}, struck again {struck_again:?}"
        );
        let (_, sent) = step_with(&mut arena, &mut walkers, &args, REPORT * report, &dead).await;
        track(&sent, &mut overseer_saw);
        // The party stays formed with all seven while bots are dead and after.
        assert!(formed(&walkers), "{:?}", members(&walkers));
        for player in killed {
            for message in &sent[player] {
                if let ServerMessage::Respawn(respawn) = message {
                    revived.insert(player, respawn.position);
                    dead.remove(&player);
                }
            }
            let walker = &walkers[player].1;
            if revived.contains_key(&player) && strikes_of(&sent[player], ids[player]).contains(&monster) {
                // It struck from inside its area, after walking back.
                assert!(walker.area.contains(walker.position) && !walker.returning);
                struck_again.insert(player);
            }
        }
    }
    for player in killed {
        // Revived at the zone's start, outside the area.
        assert_eq!(revived[&player], [4.0, 0.0, 4.0]);
        let tally = walkers[player].1.take_tally();
        assert_eq!((tally.deaths, tally.respawns), (1, 1), "{tally:?}");
        assert!(
            tally
                .events
                .iter()
                .any(|line| line.contains("outside its area: walks back")),
            "{:?}",
            tally.events
        );
        assert!(
            tally
                .events
                .iter()
                .any(|line| line.starts_with("is back in its area")),
            "{:?}",
            tally.events
        );
    }
    assert!(ended.is_empty(), "{ended:?}");
    arena.stop().await;
}

/// SRV-010 (engine #85): `--target-template` finds and strikes a monster that a GM's `spawn`
/// created, which has no spawn row, and leaves a nearer monster of another template alone.
#[tokio::test]
async fn srv_010_a_bot_strikes_a_gm_spawned_monster_of_its_target_template() {
    let _timed = Timed::start("srv_010_bots_gm_spawn");
    let content = Content::new()
        .rules(&strike_rules(1.0))
        .templates(&rows(&[
            (7, "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5"),
            (8, "nation = 2\nrun_speed = 0.0\nbody_radius = 0.5"),
        ]))
        .combat(&rows(&[
            (7, "aggression = 'peaceful'"),
            (8, "aggression = 'peaceful'"),
        ]))
        .zone(&spawns(&[(8, 27.0, 26.0)]));
    let mut arena = Arena::start(
        content,
        &[player("Seeker", 26.0, 26.0), player("Summoner", 33.0, 31.0).gm()],
    )
    .await;
    let decoy = arena.npcs[&8];
    let args = load_args("--area 20,20,40,40 --target-template 7");
    let mut walkers = vec![(0, walker(&arena, 0, &args, None))];
    assert!(walkers[0].1.pick_target(&args).is_none());
    arena.gm(1, "spawn 7").await;
    let mut targets = Vec::new();
    for report in 1..=200u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        targets.extend(strikes_of(&sent[0], arena.ids[0]));
        if targets.len() >= 3 {
            break;
        }
    }
    let spawned: Vec<EntityId> = walkers[0]
        .1
        .seen
        .iter()
        .filter(|(_, seen)| seen.template == 7)
        .map(|(&id, _)| id)
        .collect();
    assert_eq!(spawned.len(), 1, "{:?}", walkers[0].1.seen);
    assert!(targets.len() >= 3, "{targets:?}");
    assert!(
        targets
            .iter()
            .all(|&target| target == spawned[0] && target != decoy)
    );
    arena.stop().await;
}

/// WLD-080, INP-064 (engine #85): a ranged bot (attack reach 15 m) against a still monster with a
/// 27 m `reach_radius` stops within its range of the monster's edge, about 28.5 m from its centre
/// (radius share 0.5 × (0.5 + 27) + 15 − the 0.25 m approach margin), well outside its body,
/// rather than walking to its centre, and strikes from there.
#[tokio::test]
async fn srv_010_wld_080_a_ranged_bot_keeps_its_distance_from_a_large_target() {
    let _timed = Timed::start("srv_010_bots_large");
    let content = Content::new()
        .part(
            "combat",
            "radius_share = 0.5\nplayer_radius = 0.5\nreach_slack = 0.0\n",
        )
        .rules(&strike_rules(15.0))
        .templates(&rows(&[(
            9,
            "nation = 2\nrun_speed = 0.0\nbody_radius = 2.0\nreach_radius = 27.0",
        )]))
        .combat(&rows(&[(9, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(9, 64.0, 64.0)]));
    let mut arena = Arena::start(content, &[player("Archer", 64.0, 28.0)]).await;
    let boss = arena.npcs[&9];
    let args = load_args("--area 20,20,110,110");
    let mut archer = walker(&arena, 0, &args, None);
    assert_eq!(archer.attack_reach(&args), 15.0);
    assert_eq!(archer.seen[&boss].radius, Some(27.0));
    archer.mode = Mode::Hunt {
        target: boss,
        until: HUNT_LIMIT,
    };
    let mut walkers = vec![(0, archer)];
    let mut strikes = 0;
    for report in 1..=60u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        strikes += strikes_of(&sent[0], arena.ids[0])
            .iter()
            .filter(|&&target| target == boss)
            .count();
    }
    let walker = &mut walkers[0].1;
    let gap = distance(walker.position, [64.0, 0.0, 64.0]);
    // The server's reach is 13.75 + 15 = 28.75 m from the centre; the bot stops 0.25 m inside.
    assert!((27.5..=28.75).contains(&gap), "stopped {gap} m from the centre");
    assert!(strikes >= 3, "{strikes} strikes");
    let tally = walker.take_tally();
    assert_eq!(tally.corrections, 0, "{tally:?}");
    arena.stop().await;
}

/// WLD-080, INP-064 (Q-1780, engine #93): a melee load bot (attack reach 2 m) strikes a monster
/// held in place by a GM (`hold`, GM-002) whose 27 m `reach_radius` puts the reach edge 15.75 m
/// from its centre, while `derive_stats` gives a centre limit of 15 m. The first `SelfStats`
/// carries the limit, so the bot closes to 15 − 0.25 = 14.75 m rather than to 15.5 m, where the
/// server pauses every swing for `attack_centre_limit` until INP-063's stall step-ins (0.25 m
/// after two 1.5 s intervals without a strike) carry it inside: its strikes land, and none of its
/// due swings is paused for the centre limit.
#[tokio::test]
async fn srv_010_wld_080_q_1780_a_bot_strikes_a_held_monster_inside_the_centre_limit() {
    let _timed = Timed::start("srv_010_bots_centre_limit");
    let content = Content::new()
        .part(
            "combat",
            "radius_share = 0.5\nplayer_radius = 0.5\nreach_slack = 0.0\n",
        )
        .rules(
            r#"
return {
    derive_stats = function(c)
        return {hp_max = 100, mp_max = 50, attack_interval = 1.5, attack_reach = 2.0,
                attack_centre_limit = 15.0, values = {attack = 1}}
    end,
    hit_chance = function() return "normal" end,
    damage = function() return {hp = 0, mp = 0, attacker_hp = 0, attacker_mp = 0, stun = 0} end,
    regen = function() return {hp = 0, mp = 0} end,
}
"#,
        )
        .templates(&rows(&[(
            9,
            "nation = 2\nbody_radius = 2.0\nreach_radius = 27.0",
        )]))
        .combat(&rows(&[(9, "aggression = 'peaceful'")]))
        .zone(&spawns(&[(9, 64.0, 64.0)]));
    let mut arena = Arena::start(
        content,
        &[player("Raider", 64.0, 40.0), player("Warden", 90.0, 90.0).gm()],
    )
    .await;
    let boss = arena.npcs[&9];
    // The GM holds the monster in its place (GM-002), so it does not close on the bot when struck.
    arena.bots[1].target(Some(boss)).unwrap();
    arena.messages(1).await;
    arena.gm(1, "hold").await;

    let stats = arena.entries[0].stats.as_ref().unwrap();
    assert_eq!(
        (stats.attack_reach, stats.attack_centre_limit),
        (Some(2.0), Some(15.0))
    );
    let args = load_args("--area 20,20,110,110");
    let mut raider = walker(&arena, 0, &args, None);
    assert_eq!(raider.attack_reach(&args), 2.0);
    assert_eq!(raider.seen[&boss].radius, Some(27.0));
    raider.mode = Mode::Hunt {
        target: boss,
        until: HUNT_LIMIT,
    };
    let mut walkers = vec![(0, raider)];
    let (mut strikes, mut paused) = (0, 0);
    for report in 1..=80u32 {
        let sent = step(&mut arena, &mut walkers, &args, REPORT * report).await;
        strikes += strikes_of(&sent[0], arena.ids[0])
            .iter()
            .filter(|&&target| target == boss)
            .count();
        // The reason the last due swing did not happen, as it stands after this report's ticks.
        match arena.command(Command::SwingPause(arena.ids[0])).await {
            Some(Reply::SwingPause(Some("attack_centre_limit"))) => paused += 1,
            Some(Reply::SwingPause(_)) => {}
            other => panic!("{other:?}"),
        }
    }
    let walker = &mut walkers[0].1;
    let gap = distance(walker.position, [64.0, 0.0, 64.0]);
    let seen = format!("stopped {gap} m from the centre, {strikes} strikes, {paused} reports paused");
    assert!((13.5..15.0).contains(&gap), "{seen}");
    assert_eq!(paused, 0, "{seen}");
    assert!(strikes >= 3, "{seen}");
    // Held: the monster is where it was spawned.
    assert!(distance(arena.brain_of(boss).await.position, [64.0, 0.0, 64.0]) < 0.05);
    let tally = walker.take_tally();
    assert_eq!(tally.strikes as usize, strikes, "{tally:?}");
    assert_eq!(tally.corrections, 0, "{tally:?}");
    arena.stop().await;
}
