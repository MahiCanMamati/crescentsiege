//! The zone's live state (`zone/live.rs`) seen from the running server: GM visibility, GM
//! level changes and speed factors, emotes and posture, and the interest area's spawns and
//! despawns, each through a real session and its zone.

use cs_bot::proto::{EntityDespawnReason, ServerMessage};
use tracing::instrument::WithSubscriber;

use super::*;

/// Whether `messages` spawn the entity `id`.
fn spawned(messages: &[ServerMessage], id: EntityId) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, ServerMessage::EntitySpawn(spawn) if spawn.id == id))
}

/// Whether `messages` despawn the entity `id` as `reason`.
fn despawned(messages: &[ServerMessage], id: EntityId, reason: EntityDespawnReason) -> bool {
    messages.iter().any(|message| {
        matches!(message, ServerMessage::EntityDespawn(despawn)
            if despawn.id == id && despawn.reason == reason)
    })
}

/// GM-002 `invisible` (level 2): an account above the command's level, an administrator
/// (level 3), hides and shows itself as a level-2 GM does: a level-0 player in view gets
/// `EntityDespawn { left }` on `invisible on` and its `EntitySpawn` again on `invisible off`.
#[tokio::test]
async fn gm_002_an_administrator_hides_and_shows_itself_with_invisible() {
    let _timed = Timed::start("gm_002_administrator_invisible");
    let world = World::start(Content::new()).await;
    let ordinary = world.player(Seed::new("Onlooker").at(8.0, 4.0)).await;
    let admin = world
        .player(Seed::new("Overseer").gm(GmLevel::Administrator))
        .await;
    let (mut bot, entity, _) = world.join("Onlooker", ordinary).await;
    let (mut admin_bot, admin_entity, _) = world.join("Overseer", admin).await;
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(spawned(&seen, admin_entity), "{seen:?}");

    assert_eq!(gm(&mut admin_bot, "invisible on").await, "invisible");
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(
        despawned(&seen, admin_entity, EntityDespawnReason::Left),
        "{seen:?}"
    );

    assert_eq!(gm(&mut admin_bot, "invisible off").await, "visible");
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(spawned(&seen, admin_entity), "{seen:?}");
    world.end().await;
}

/// Whether `messages` hold a `SelfStats`.
fn stats_sent(messages: &[ServerMessage]) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, ServerMessage::SelfStats(_)))
}

/// GM-002 `invisible`, WLD-010 (a GM level change applies live, without re-entry): a hidden GM
/// raised to administrator, and lowered back to level 2, keeps what its level gave it: it stays
/// hidden from a level-0 player and is sent no fresh `SelfStats`, since nothing of it ended. That
/// player raised to level 1 sees it at once, and lowered again loses it. The GM lowered to level 0 is sent
/// fresh `SelfStats` (its GM speed factor ends, as the socket test
/// `wld_010_live_movement_locks_and_gm_level_apply_without_reentry` checks).
#[tokio::test]
async fn gm_002_wld_010_a_hidden_gm_raised_to_administrator_stays_hidden_and_a_lowered_one_gets_fresh_stats()
{
    let _timed = Timed::start("gm_002_live_level_change");
    let world = World::start(Content::new()).await;
    let ordinary = world.player(Seed::new("Onlooker").at(8.0, 4.0)).await;
    let keeper = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let (mut bot, entity, _) = world.join("Onlooker", ordinary).await;
    let (mut keeper_bot, keeper_entity, _) = world.join("Keeper", keeper).await;
    assert_eq!(gm(&mut keeper_bot, "invisible on").await, "invisible");
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(
        despawned(&seen, keeper_entity, EntityDespawnReason::Left),
        "{seen:?}"
    );
    zone_barrier(&mut keeper_bot, keeper_entity).await;

    // Raised to administrator, then back to level 2: still a GM throughout.
    let server = world.server();
    for level in [GmLevel::Administrator, GmLevel::GameMaster] {
        assert!(
            server
                .set_character_gm_level_for_test(WORLD, 1, keeper, level)
                .await
        );
        let seen = zone_barrier(&mut keeper_bot, keeper_entity).await;
        assert!(!stats_sent(&seen), "{level:?}: {seen:?}");
        let seen = zone_barrier(&mut bot, entity).await;
        assert!(!spawned(&seen, keeper_entity), "{level:?}: {seen:?}");
    }

    // The level-0 player raised to level 1 is spawned the hidden GM at once, and lowered again
    // gets its `EntityDespawn { left }`.
    assert!(
        server
            .set_character_gm_level_for_test(WORLD, 1, ordinary, GmLevel::Helper)
            .await
    );
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(spawned(&seen, keeper_entity), "{seen:?}");
    assert!(
        server
            .set_character_gm_level_for_test(WORLD, 1, ordinary, GmLevel::Player)
            .await
    );
    let seen = zone_barrier(&mut bot, entity).await;
    assert!(
        despawned(&seen, keeper_entity, EntityDespawnReason::Left),
        "{seen:?}"
    );

    assert!(
        server
            .set_character_gm_level_for_test(WORLD, 1, keeper, GmLevel::Player)
            .await
    );
    let seen = zone_barrier(&mut keeper_bot, keeper_entity).await;
    assert!(stats_sent(&seen), "{seen:?}");
    world.end().await;
}

/// GM-002 `speed <factor>` (level 2), WLD-010: a GM of level 2 and an administrator (level 3)
/// alike set their speed factor and move at it: a run of
/// 4 m in the tick after entering is within twice the GM turbo run speed (4.5 m/s × 10 × 2 ×
/// 0.05 s × 1.2 + 0.5 m slack = 5.9 m), where the unchanged factor allows 3.2 m.
#[tokio::test]
async fn gm_002_wld_010_speed_sets_the_factor_of_a_gm_and_of_an_administrator() {
    let _timed = Timed::start("gm_002_speed_levels");
    let world = World::start(Content::new()).await;
    for (name, level) in [
        ("Keeper", GmLevel::GameMaster),
        ("Overseer", GmLevel::Administrator),
    ] {
        let id = world.player(Seed::new(name).gm(level)).await;
        let (mut bot, entity, _) = world.join(name, id).await;
        zone_barrier(&mut bot, entity).await;
        assert_eq!(gm(&mut bot, "speed 2").await, "speed factor set to 2");
        bot.move_input(cs_bot::proto::MoveInput {
            seq: 1,
            tick: u32::MAX,
            position: [10.0, 0.0, 4.0],
            heading: 0.0,
            mode: cs_bot::proto::MoveMode::Run,
            speed: None,
        })
        .unwrap();
        zone_barrier(&mut bot, entity).await;
        world.tick_zone(WORLD, 1, 1).await.unwrap();
        let seen = zone_barrier(&mut bot, entity).await;
        assert!(
            !seen
                .iter()
                .any(|message| matches!(message, ServerMessage::MoveCorrection(_))),
            "{name}: {seen:?}"
        );
    }
    world.end().await;
}

/// WLD-012: a correction that makes the character a suspect is logged as suspected speed
/// hacking whether or not debug logging is on. Here the log takes every line of the
/// `cs_server::zone` target and none of its modules', so the zone's move code runs with debug
/// logging off. With `move.suspect_count` 2 and `move.suspect_grace` 0.2 s, a correction 0.05 s
/// after entering is not counted, the ones 0.3 s after entering and 0.25 s after that are: the
/// second logs "suspected speed hacking".
#[tokio::test]
async fn wld_012_a_suspect_is_logged_with_debug_logging_off() {
    let _timed = Timed::start("wld_012_suspect_log");
    // Reads lines from a scoped subscriber, so it runs alone (crate::test_process).
    if !crate::test_process::alone(concat!(
        module_path!(),
        "::wld_012_a_suspect_is_logged_with_debug_logging_off"
    )) {
        return;
    }
    let audit = super::gm_commands::Audit::default();
    let release = Content::new()
        .part("move", "suspect_count = 2\nsuspect_grace = 0.2\n")
        .build();
    let config = World::config(&release, |_| ());
    let harness = Harness::start(config)
        .with_subscriber(audit.subscriber("cs_server::zone"))
        .await
        .unwrap();
    let world = World {
        harness,
        _release: release,
    };
    let id = world.player(Seed::new("Leaper")).await;
    let (mut bot, entity, _) = world.join("Leaper", id).await;
    // Ten metres up in the air is never accepted.
    for (seq, ticks_before) in [(1, 0), (2, 4), (3, 4)] {
        world.tick_zone(WORLD, 1, ticks_before).await.unwrap();
        bot.move_input(cs_bot::proto::MoveInput {
            seq,
            tick: u32::MAX,
            position: [6.0, 10.0, 4.0],
            heading: 0.0,
            mode: cs_bot::proto::MoveMode::Stop,
            speed: None,
        })
        .unwrap();
        zone_barrier(&mut bot, entity).await;
        world.tick_zone(WORLD, 1, 1).await.unwrap();
        message(&mut bot, |message| match message {
            ServerMessage::MoveCorrection(correction) if correction.seq == seq => Some(()),
            _ => None,
        })
        .await;
    }
    let logged = timeout(WATCHDOG, async {
        while !audit.text().contains("suspected speed hacking") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(logged.is_ok(), "{}", audit.text());
    world.end().await;
}

/// ZON-050: a teleport within the zone runs the arrival check on its point, as entering the
/// world does: a GM facing +z sent by `goto 1 10 10` to a point 0.3 m in front of an `arrival`
/// face is placed 1 m (`arrival.push`) back from it, at (10, 0, 9), and told so by `Teleport`.
#[tokio::test]
async fn zon_050_a_teleport_places_the_character_off_a_nearby_arrival_face() {
    let _timed = Timed::start("zon_050_teleport");
    let wall = cs_formats::zone::Face {
        vertices: [[0.0, -10.0, 10.3], [40.0, -10.0, 10.3], [20.0, 40.0, 10.3]],
        wall: false,
        arrival: true,
    };
    let world = World::start(Content::new().faces(vec![wall])).await;
    let id = world.player(Seed::new("Keeper").gm(GmLevel::GameMaster)).await;
    let (mut bot, entity, _) = world.join("Keeper", id).await;
    zone_barrier(&mut bot, entity).await;
    bot.gm_command("goto 1 10 10").unwrap();
    let position = message(&mut bot, |message| match message {
        ServerMessage::Teleport(teleport) => Some(teleport.position),
        _ => None,
    })
    .await;
    assert!(
        (position[0] - 10.0).abs() < 1e-3 && position[1].abs() < 1e-3 && (position[2] - 9.0).abs() < 1e-3,
        "{position:?}"
    );
    world.end().await;
}

/// MSG-001 `EntitySpawn.arrival` (Q-1473): players only, set in the spawns sent for a player's
/// entry into the world. A player in view of a joining player is sent its spawn with
/// `arrival: Some(Enter)`; its own and the zone's other entities' spawns carry none.
#[tokio::test]
async fn msg_001_q_1473_an_entering_player_is_spawned_with_arrival_enter() {
    use cs_bot::proto::ArrivalKind;
    let _timed = Timed::start("q_1473_arrival");
    let world = World::start(Content::new()).await;
    let onlooker = world.player(Seed::new("Onlooker").at(8.0, 4.0)).await;
    let newcomer = world.player(Seed::new("Newcomer")).await;
    let (mut bot, entity, _) = world.join("Onlooker", onlooker).await;
    zone_barrier(&mut bot, entity).await;
    let (_newcomer_bot, newcomer_entity, _) = world.join("Newcomer", newcomer).await;
    let seen = zone_barrier(&mut bot, entity).await;
    let arrivals: Vec<_> = seen
        .iter()
        .filter_map(|message| match message {
            ServerMessage::EntitySpawn(spawn) => Some((spawn.id, spawn.arrival)),
            _ => None,
        })
        .collect();
    assert_eq!(arrivals, [(newcomer_entity, Some(ArrivalKind::Enter))]);
    world.end().await;
}

/// The text of the next `ChatReceive` `bot` is sent.
async fn heard(bot: &mut Bot) -> String {
    message(bot, |message| match message {
        ServerMessage::ChatReceive(line) => Some(line.text),
        _ => None,
    })
    .await
}

/// WLD-040 `chat.shout_mp_percent`: a shout costs that share of the speaker's maximum MP and is
/// not sent without it. With 67%, a full speaker's first shout is sent (back to it too) and
/// leaves it the rest (`SelfStats`); its second is dropped, and its next `say` is the next line it
/// hears.
#[tokio::test]
async fn wld_040_a_shout_without_its_mp_share_is_not_sent() {
    use cs_bot::proto::{ChatChannel, ChatSend};
    let _timed = Timed::start("wld_040_shout_mp");
    let world = World::start(Content::new().part("chat", "shout_mp_percent = 67\n")).await;
    let id = world.player(Seed::new("Crier")).await;
    let (mut bot, _, _) = world.join("Crier", id).await;
    for (channel, text) in [
        (ChatChannel::Shout, "first"),
        (ChatChannel::Shout, "unpaid"),
        (ChatChannel::Say, "after"),
    ] {
        bot.send_chat(ChatSend {
            channel,
            to: None,
            text: text.to_owned(),
        })
        .unwrap();
    }
    let stats = message(&mut bot, |message| match message {
        ServerMessage::SelfStats(stats) => Some(stats),
        _ => None,
    })
    .await;
    // Entered with full MP, it paid 67% of its maximum, rounded down.
    assert_eq!(stats.mp, stats.mp_max - stats.mp_max * 67 / 100, "{stats:?}");
    assert_eq!(heard(&mut bot).await, "first");
    assert_eq!(heard(&mut bot).await, "after");
    world.end().await;
}
