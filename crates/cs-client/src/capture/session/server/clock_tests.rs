//! Q-2023 (REF-030): the capture replay's embedded server keeps the replay's virtual clock, not real time.

use std::{path::Path, time::Duration};

use cs_proto::ServerMessage;

use super::{
    Embedded,
    clock::ServerRuntime,
    setup_tests::{login_own, release, replay_release},
    zone_spawn,
};

/// The replay's step in these tests (20 frames a second).
const STEP: Duration = Duration::from_millis(50);

/// Zone 1 with a spawn walking a loop near the start point (template 1) and one wandering at random (template 2); the
/// corpse goes half a second after a death and the walker respawns a second after it.
const WALKERS: [(&str, &str); 4] = [
    (
        "zones/synthetic.cszsrv",
        "format = 1\nstart = { position = [7.0, 0.25, 7.0], heading = 0.0 }\n\
         [[spawn]]\ntemplate = 1\nposition = [9.0, 0.0, 9.0]\nmove = 'path_loop'\n\
         path = [[9.0, 9.0], [15.0, 9.0], [15.0, 15.0], [9.0, 15.0]]\nrespawn = 1.0\n\
         [[spawn]]\ntemplate = 2\narea = { circle = [11.0, 11.0, 4.0] }\nmove = 'wander'\n",
    ),
    (
        "tables/npc_templates.toml",
        "[[row]]\nid = 1\nkind = 'npc'\nname = 'npc.walker'\n[[row]]\nid = 2\nkind = 'npc'\nname = 'npc.wanderer'\n",
    ),
    (
        "tables/npc_combat.toml",
        "[[row]]\nid = 1\nhp_max = 100\naggression = 'passive'\nidle_time = 0.3\n\
         [[row]]\nid = 2\nhp_max = 100\naggression = 'passive'\nidle_time = 0.3\n",
    ),
    ("profile/npc.toml", "corpse_time = 0.5\n"),
];

const START: &str = "[session.start.character]
race = 1
class = 1
level = 2
zone = 1
position = [7, 0, 7]
heading = 0
";

/// A replay of the walkers' zone whose character a client bot plays: before each step (`before` runs first, as the
/// harness's own work between steps does), the server is run to the step's time as the replay's client runs it, and
/// the step takes what the server sent by then. Returns, per step, what the character received.
fn replay(root: &Path, steps: u32, mut before: impl FnMut(u32, &Embedded)) -> Vec<Vec<String>> {
    let release = release(&root.join("content"), None, "per_level", &WALKERS, &[]);
    let local = replay_release(root, START, &release).unwrap();
    let (mut bot, _, _) = local.runtime.block_on(login_own(&local));
    let pump = local.pump();
    let mut log = Vec::new();
    for step in 1..=steps {
        before(step, &local);
        log.push(match &pump {
            Some(pump) => {
                pump.settle().unwrap();
                pump.advance_to(STEP * step).unwrap();
                let mark = pump.mark().expect("the replay's character is in the world");
                local.runtime.block_on_held(receive_to(&mut bot, &mark))
            }
            // A server on real time: the step's time passes in real time.
            None => {
                std::thread::sleep(STEP);
                local.runtime.block_on(received(&mut bot))
            }
        });
    }
    drop(pump);
    drop(bot);
    local.shutdown().unwrap();
    log
}

/// What the bot receives before the clock's marker `mark`.
async fn receive_to(bot: &mut cs_bot::Bot, mark: &str) -> Vec<String> {
    let mut messages = Vec::new();
    loop {
        match bot.recv().await.unwrap() {
            ServerMessage::NoticeLines(notice) if notice.lines == [mark] => return messages,
            message => messages.extend(described(&message)),
        }
    }
}

/// What the bot has received so far.
async fn received(bot: &mut cs_bot::Bot) -> Vec<String> {
    let mut messages = Vec::new();
    while let Ok(message) = tokio::time::timeout(Duration::from_millis(5), bot.recv()).await {
        messages.extend(described(&message.unwrap()));
    }
    messages
}

/// A received message as the comparison sees it; the wall-clock time the server sends is real time by design.
fn described(message: &ServerMessage) -> Option<String> {
    (!matches!(message, ServerMessage::ServerClock(_))).then(|| format!("{message:?}"))
}

/// The steps at which a message whose description starts with `name` arrived.
fn steps_with(log: &[Vec<String>], name: &str) -> Vec<usize> {
    log.iter()
        .enumerate()
        .filter(|(_, messages)| messages.iter().any(|message| message.starts_with(name)))
        .map(|(step, _)| step + 1)
        .collect()
}

/// Q-2023: two replays of the same capture send the client the same NPC moves by every step, however differently
/// the harness is paced: the walker's loop and the wanderer's random walk run on the replay's clock.
#[test]
fn ref_q2023_npc_moves_by_each_step_repeat_run_to_run() {
    let temp = tempfile::tempdir().unwrap();
    let steps = 120;
    let brisk = replay(&temp.path().join("brisk"), steps, |_, _| {});
    // The second run's harness is slow and uneven, as a replay drawing frames is.
    let slow = replay(&temp.path().join("slow"), steps, |step, _| {
        std::thread::sleep(Duration::from_millis(u64::from(step * 7 % 23)));
    });
    let moves = steps_with(&brisk, "EntityMove");
    assert!(
        moves.len() >= 4,
        "the walkers moved at only {moves:?} of {steps} steps: {brisk:#?}"
    );
    for (step, (brisk, slow)) in brisk.iter().zip(&slow).enumerate() {
        assert_eq!(
            brisk,
            slow,
            "step {}: what the server sent by it differs",
            step + 1
        );
    }
}

/// Q-2023: a timer of the server's (a corpse's removal, then its respawn) ends at the same step of the replay's clock
/// whether the harness runs faster or far slower than real time.
#[test]
fn ref_q2023_server_timers_end_at_the_same_replay_step_however_slow_the_harness() {
    const KILL: u32 = 4;
    let temp = tempfile::tempdir().unwrap();
    let run = |name: &str, pause: Duration| {
        let log = replay(&temp.path().join(name), 50, |step, local| {
            if step == KILL {
                let (world, zone) = (local.world, local.replay.unwrap().1);
                let (walker, _) = local
                    .runtime
                    .block_on_held(zone_spawn(&local.server, world, zone, 1))
                    .unwrap();
                local
                    .runtime
                    .block_on_held(local.server.kill_npc_for_test(world, zone, walker, None))
                    .unwrap();
            }
            std::thread::sleep(pause);
        });
        let despawned = steps_with(&log, "EntityDespawn");
        let spawned: Vec<_> = steps_with(&log, "EntitySpawn")
            .into_iter()
            .filter(|&step| step > KILL as usize)
            .collect();
        (despawned, spawned)
    };
    // Each step of the slow run takes three times its 50 ms of replay time; the brisk run's far less.
    let brisk = run("brisk", Duration::ZERO);
    let slow = run("slow", STEP * 3);
    assert_eq!(
        brisk, slow,
        "(despawn steps, respawn steps) of the brisk and slow runs"
    );
    let (despawned, spawned) = brisk;
    // The kill comes after step 3's time (0.15 s): the corpse goes 0.5 s (10 steps) later and the walker is back 1 s
    // (20 steps) after the death, each on the zone's next tick.
    let first = |steps: &[usize]| steps.first().copied().unwrap_or_default();
    assert!(
        (13..=15).contains(&first(&despawned)),
        "the corpse went at step {despawned:?}"
    );
    assert!(
        (23..=25).contains(&first(&spawned)),
        "the walker respawned at step {spawned:?}"
    );
}

/// Q-2023: the server's work on its runtime's blocking pool (a rule run, as `derive_stats` is when a character enters
/// the world) is done once the clock settles, however long it takes in real time, and takes no time on the clock: a
/// server task that waits for two such runs, one after the other, has finished when the harness's settle returns.
#[test]
fn ref_q2023_settling_waits_for_the_servers_blocking_work() {
    let runtime = ServerRuntime::virtual_clock().unwrap();
    let before = runtime.now();
    let (done, finished) = std::sync::mpsc::channel();
    runtime.block_on_held(async move {
        drop(tokio::spawn(async move {
            for _ in 0..2 {
                tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(100)))
                    .await
                    .unwrap();
            }
            done.send(()).unwrap();
        }));
    });
    runtime.settle().unwrap();
    assert!(
        finished.try_recv().is_ok(),
        "the settled server had not finished its blocking work"
    );
    assert_eq!(runtime.now(), before, "settling moved the server's clock");
}
