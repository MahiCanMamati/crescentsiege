use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use cs_engine::assets::Result;
use cs_formats::table::{KeyPart, Value};
use cs_platform::input::{ButtonState, CursorPosition, MouseButton};
use cs_server::server::DropOutcome;
use cs_world::{
    entities::{Entity, EntityId, Kind, Life, anim::Bindings},
    movement::{MovementSettings, Vec3},
};
use serde::Serialize;
use serde_json::{Value as Json, json};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

use super::{
    Embedded, Live, RATE, Reading, binding, click_world, heading, id, paced_frame, prepare, press_action,
    queue_chord, string, uint,
};
use crate::{
    front::{FrontRuntime, Screen},
    session::messages::ServerMessage,
    world::pick::{Selection, press_point::PressCandidate},
};

const MAX_KILLS: usize = 5;
const KILL_TIMEOUT: Duration = Duration::from_secs(60);
const LOOT_TIMEOUT: Duration = Duration::from_secs(5);
const MONSTER_RADIUS_METRES: f32 = 40.0;
const MODEL_TIMEOUT: Duration = Duration::from_secs(20);
/// Measurement windows per action, when the server corrects the movement during a window.
const MEASURE_ATTEMPTS: usize = 3;
/// The movement-speed skill step's runs, before and after the buff.
const RUN_SECONDS: u16 = 2;

#[derive(Default)]
pub(super) struct Measurements {
    run_mps: Option<f32>,
    stat: Option<i32>,
}

#[derive(Serialize)]
struct Travel {
    action: &'static str,
    seconds: f32,
    expected_metres: f32,
    measured_metres: f32,
    frames: usize,
    mismatched_frames: usize,
    expected_clips: Vec<String>,
    measured_clips: std::collections::BTreeSet<String>,
    move_corrections: usize,
    /// The heading the window ran along, chosen clear of what would stop it before it started.
    heading: Option<heading::RunHeading>,
    /// Where the window stopped short although nothing held its movement and the server sent no correction.
    blocked_at: Option<heading::RunStop>,
    /// Earlier windows the server's `MoveCorrection` cut short; the window above replaced them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    corrected_attempts: Vec<CorrectedAttempt>,
    /// Earlier windows that stopped short (`blocked_at`); the window above replaced them, along another heading.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    blocked_attempts: Vec<BlockedAttempt>,
}

#[derive(Serialize)]
struct CorrectedAttempt {
    measured_metres: f32,
    mismatched_frames: usize,
    move_corrections: usize,
}

#[derive(Serialize)]
struct BlockedAttempt {
    measured_metres: f32,
    mismatched_frames: usize,
    blocked_at: heading::RunStop,
    heading: Option<heading::RunHeading>,
}

impl Travel {
    fn passed(&self) -> bool {
        self.mismatched_frames == 0 && within(self.measured_metres, self.expected_metres)
    }

    /// Whether the window measured something other than the client's own walk or run: the server corrected it, or
    /// it stopped short. Such a window is measured again.
    fn measure_again(&self) -> bool {
        self.move_corrections > 0 || self.blocked_at.is_some()
    }

    /// The run speed the movement-speed step compares its buffed run with: only from a window that ran unstopped
    /// and covered its expected distance. Otherwise that step measures its own.
    fn baseline_mps(&self) -> Option<f32> {
        (self.blocked_at.is_none() && within(self.measured_metres, self.expected_metres))
            .then(|| self.measured_metres / self.seconds)
    }
}

pub(super) fn walk_and_run(live: &mut Live<'_>, measurements: &mut Measurements) -> Result<Reading> {
    live.link.borrow_mut().sample_world();
    enter_world(live)?;
    let stat = move_speed_stat(&live.front);
    let initial = live.front.world_player().and_then(|player| {
        player
            .character
            .stats
            .iter()
            .find(|(id, _)| Some(u32::from(*id)) == stat)
            .map(|(_, value)| *value)
    });
    measurements.stat = received_stat(live, stat).or(initial);
    let factor = measurements.stat.map_or(1.0, |value| value as f32 / 100.0);
    let settings = MovementSettings::from_profile(&live.front.content.profile);
    let walk = travel(live, false, 5, settings.walk_speed * factor)?;
    let run = travel(live, true, 5, settings.run_speed * factor)?;
    measurements.run_mps = run.baseline_mps();
    Ok(Reading::new(
        walk.passed() && run.passed(),
        json!({"move_speed": measurements.stat, "walk": walk, "run": run}),
    ))
}

/// Enters the world from character select with the selected character, as a player would: `start`, then past the
/// entry overlays and story windows, until the own model has loaded.
///
/// The world entry step (TST-042) may already have left the player's character in the world, when the release gives
/// no way back to character select; then the start is not pressed again.
pub(super) fn enter_world(live: &mut Live<'_>) -> Result<()> {
    if live.front.screen() != Screen::World {
        // GST-101, GST-104A: the bar's `start`, or Enter where the select window has none.
        super::press_start(live)?;
    }
    await_entered(live)
}

/// Waits, after a start on character select, until the character has entered the world: the world screen with its
/// entities loaded, past the entry overlays and story windows, and the own model loaded.
pub(super) fn await_entered(live: &mut Live<'_>) -> Result<()> {
    live.until("world entry", super::super::live::world_ready)?;
    // Entry may display a profile-authored overlay before the player can move.
    for _ in 0..6 {
        live.skip_entry_scene(live.front.front_time().now);
        live.step()?;
    }
    // NQP-051 (Q-1230): while story windows show, they take every key press, so a player clicks through
    // the intro before moving. It may start after the first frames, once the quest list arrives.
    let mut story_frames = 0;
    while live.front.story_windows_shown() {
        if live.front.story_dialogue_shown() {
            return Err(
                "a story dialogue is showing on entry; only one of its choices ends it (NQP-051)".into(),
            );
        }
        if story_frames >= (RATE * 30.0) as usize {
            return Err("story windows still showing 30 s after entry (NQP-051)".into());
        }
        live.skip_entry_scene(live.front.front_time().now);
        paced_frame(live)?;
        story_frames += 1;
    }
    await_own_model(live)?;
    Ok(())
}

/// The expected clips come from the own model, which loads off the frame and first shows a placeholder that binds
/// none. The step waits for the loaded model rather than for a number of frames.
fn await_own_model(live: &mut Live<'_>) -> Result<()> {
    let own_id = own(&live.front)?.id;
    let deadline = Instant::now() + MODEL_TIMEOUT;
    while live.renderer.scene.entity_clips(own_id).is_none() {
        if Instant::now() >= deadline {
            return Err(format!(
                "the own character's model did not load within {} s of entry",
                MODEL_TIMEOUT.as_secs()
            )
            .into());
        }
        paced_frame(live)?;
    }
    Ok(())
}

/// A server tick that runs late drops the move reports above its per-tick cap (ARCH-082) and corrects the next one
/// as too far (WLD-010). The correction places the character back and stops it for a frame, so that window no longer
/// measures the client's walk or run; it is measured again.
///
/// Each window first turns to a heading whose path is clear for its expected distance, as the movement-speed step's
/// runs do (#77): a character, the static world or the zone's edge in the way holds a held `move_forward` where it
/// is (INP-090, INP-093), which would show as a slow walk or run in the idle clip. A window that still stops short
/// is measured again along another heading.
fn travel(live: &mut Live<'_>, run: bool, seconds: u16, expected_mps: f32) -> Result<Travel> {
    let mut corrected = Vec::new();
    let mut blocked = Vec::new();
    let mut stops = Vec::new();
    loop {
        let heading = heading::face_clear_heading(live, expected_mps * f32::from(seconds), &stops)?;
        let mut sample = travel_window(live, run, seconds, expected_mps)?;
        sample.heading = Some(heading);
        if !sample.measure_again() || corrected.len() + blocked.len() + 1 >= MEASURE_ATTEMPTS {
            sample.corrected_attempts = corrected;
            sample.blocked_attempts = blocked;
            return Ok(sample);
        }
        if let Some(stop) = sample.blocked_at {
            stops.push(stop);
            blocked.push(BlockedAttempt {
                measured_metres: sample.measured_metres,
                mismatched_frames: sample.mismatched_frames,
                blocked_at: stop,
                heading: sample.heading,
            });
        } else {
            corrected.push(CorrectedAttempt {
                measured_metres: sample.measured_metres,
                mismatched_frames: sample.mismatched_frames,
                move_corrections: sample.move_corrections,
            });
        }
    }
}

fn travel_window(live: &mut Live<'_>, run: bool, seconds: u16, expected_mps: f32) -> Result<Travel> {
    set_run(live, run)?;
    let action = if run { "run" } else { "walk" };
    let mut bindings = Bindings::new(Some(&live.front.content.profile), 0);
    let own_before = own(&live.front)?;
    let own_id = own_before.id;
    let idle = bindings.authored_clips(own_before, "idle");
    let expected: Vec<_> = bindings
        .authored_clips(own_before, action)
        .into_iter()
        .filter(|clip| !idle.contains(clip) && Bindings::loaded_clip_name(own_before, *clip) != Some("idle"))
        .collect();
    let expected_clips = expected
        .iter()
        .filter_map(|&clip| Bindings::loaded_clip_name(own_before, clip).map(str::to_owned))
        .collect();
    let frames = (RATE * f64::from(seconds)) as usize;
    let mut sample = Travel {
        action,
        seconds: f32::from(seconds),
        expected_metres: expected_mps * f32::from(seconds),
        measured_metres: 0.0,
        frames,
        mismatched_frames: 0,
        expected_clips,
        measured_clips: Default::default(),
        move_corrections: 0,
        heading: None,
        blocked_at: None,
        corrected_attempts: Vec::new(),
        blocked_attempts: Vec::new(),
    };
    let chord = binding(&live.front.content.profile, "move_forward")?;
    take_corrections(live);
    let mut watch = heading::StopWatch::default();
    queue_chord(live, &chord, ButtonState::Pressed)?;
    let mut previous = own(&live.front)?.motion.displayed.position;
    for _ in 0..frames {
        paced_frame(live)?;
        let held = movement_held(&live.front)?;
        let facing = live
            .front
            .world_controls()
            .ok_or("world controls unavailable")?
            .mover
            .heading;
        let own = own(&live.front)?;
        let current = own.motion.displayed.position;
        let delta = current - previous;
        let metres = delta.x.hypot(delta.z);
        sample.measured_metres += metres;
        previous = current;
        let corrections = take_corrections(live);
        sample.move_corrections += corrections;
        watch.frame(metres, held, corrections, current, facing);
        let main = live.renderer.scene.entity_clips(own_id).map(|(main, _)| main);
        sample.mismatched_frames += usize::from(main.is_none_or(|clip| !expected.contains(&clip)));
        let name = main
            .and_then(|clip| Bindings::loaded_clip_name(own, clip))
            .unwrap_or("(no model)");
        sample.measured_clips.insert(name.into());
    }
    queue_chord(live, &chord, ButtonState::Released)?;
    paced_frame(live)?;
    sample.blocked_at = watch.stop();
    Ok(sample)
}

fn set_run(live: &mut Live<'_>, run: bool) -> Result<()> {
    let running = |live: &Live<'_>| -> Result<bool> {
        Ok(live
            .front
            .world_controls()
            .ok_or("world controls unavailable")?
            .mover
            .running)
    };
    if running(live)? != run {
        press_action(live, "toggle_run")?;
    }
    if running(live)? != run {
        return Err(format!("run mode stayed {} after toggle_run", !run).into());
    }
    Ok(())
}

/// The `MoveCorrection`s received since the last world sample was taken.
fn take_corrections(live: &Live<'_>) -> usize {
    live.link
        .borrow_mut()
        .take_world_sample()
        .iter()
        .filter(|message| matches!(message, ServerMessage::MoveCorrection { .. }))
        .count()
}

fn own(front: &FrontRuntime) -> Result<&Entity> {
    front
        .world_entities()
        .and_then(|store| store.own_entity())
        .ok_or_else(|| "own entity unavailable".into())
}

fn within(actual: f32, expected: f32) -> bool {
    expected > 0.0 && (actual - expected).abs() <= 0.05 * expected
}

/// The monster the attack step chooses (TST-042 step 3, #83): the one `target_nearest_enemy` would select now by the
/// world's own rule (INP-062: its candidates, the 3-D distance from the player's position, its order) among those
/// [`fights`] accepts; with its distance.
pub(super) fn nearest_monster(
    front: &FrontRuntime,
    skipped: &BTreeSet<EntityId>,
    qualifies: impl Fn(u32) -> bool,
) -> Result<Option<(EntityId, f32)>> {
    let keys = front
        .world_key_targets()
        .ok_or("world entities or controls unavailable")?;
    Ok(keys.nearest(|entity, distance| fights(entity, distance, skipped, &qualifies)))
}

/// The attack step's criteria for a monster to fight: a live monster of a template `qualifies` accepts, within 40 m,
/// that the step has not `skipped` as unreachable (Q-1990).
fn fights(
    entity: &Entity,
    distance: f32,
    skipped: &BTreeSet<EntityId>,
    qualifies: impl Fn(u32) -> bool,
) -> bool {
    entity.kind == Kind::Monster
        && entity.life == Life::Alive
        && distance <= MONSTER_RADIUS_METRES
        && !skipped.contains(&entity.id)
        && qualifies(entity.template)
}

pub(super) fn attack(live: &mut Live<'_>, server: &Embedded) -> Result<Reading> {
    let mut outcomes = server
        .subscribe_drop_outcomes()
        .ok_or("embedded server has no drop outcome feed")?;
    let mut checks = prepare::DamageChecks::default();
    Ok(attempts(|attempt, skipped| {
        let mut prepared = Vec::new();
        let mut area = None;
        let (reading, end) = prepare::monster(
            live,
            server,
            attempt > 0,
            skipped,
            &mut checks,
            &mut area,
            &mut prepared,
        )
        .and_then(|(target, distance, qualifies)| {
            fight(live, target, distance, skipped, &qualifies, &mut outcomes)
        })
        .unwrap_or_else(|error| {
            (
                Reading::error(error),
                End::Fought {
                    died: false,
                    outcome: None,
                },
            )
        });
        Attempt {
            reading,
            end,
            prepared,
            area,
        }
    }))
}

/// How one of the attack step's attempts ended.
#[derive(Debug, Clone, Copy)]
enum End {
    /// The monster was fought: whether it died, and the server's drop outcome for it.
    Fought {
        died: bool,
        outcome: Option<DropOutcome>,
    },
    /// The client reported the monster cannot be reached and sent no attack request in the 10 s after (Q-1990).
    Skipped(EntityId),
}

/// One of the attack step's attempts: its reading, how it ended, and its preparation.
struct Attempt {
    reading: Reading,
    end: End,
    prepared: Vec<prepare::CommandResult>,
    area: Option<prepare::MonsterSpawn>,
}

/// TST-042 step 3's attempts, up to 5 (Q-1240): `attempt` fights the next monster, given its index and the monsters
/// skipped so far, which it must not take again. A kill that rolled no drop is followed by another attempt; a
/// skipped monster (Q-1990) is too, and counts against the 5. The step's reading is the last attempt's, with the
/// preparation, kills, skipped monsters and warnings of them all. When the attempts run out without a drop, the
/// step passes with a warning naming the kills and the skipped monsters, if there was at least one kill; when every
/// attempt was skipped it fails, having no kill to check.
fn attempts(mut attempt: impl FnMut(usize, &BTreeSet<EntityId>) -> Attempt) -> Reading {
    let mut prepared = Vec::new();
    let mut spawn_area = None;
    let mut kills = Vec::new();
    let mut skips = Vec::new();
    let mut skipped = BTreeSet::new();
    let mut no_drops = Vec::new();
    let mut result = Reading::new(false, json!({}));
    for index in 0..MAX_KILLS {
        let Attempt {
            mut reading,
            end,
            prepared: mut commands,
            area,
        } = attempt(index, &skipped);
        let kept = match end {
            End::Skipped(_) => Some(&mut skips),
            End::Fought { died, outcome } => (died || outcome.is_some()).then_some(&mut kills),
        };
        if let Some(list) = kept
            && let Some(fields) = reading.measured.as_object_mut()
        {
            fields.insert("prepared".into(), json!(commands));
            fields.insert("spawn_area".into(), json!(area));
            list.push(reading.measured.clone());
        }
        prepared.append(&mut commands);
        if area.is_some() {
            spawn_area = area;
        }
        result = reading;
        match end {
            End::Skipped(target) => {
                skipped.insert(target);
                // A skip fails nothing by itself: the kills before it decide, as below.
                result.passed = !no_drops.is_empty();
            }
            End::Fought { outcome, .. } => {
                let Some(no_drop) = outcome.filter(|outcome| result.passed && outcome.bundle.is_none())
                else {
                    break;
                };
                no_drops.push(json!({"target": no_drop.victim, "template": no_drop.template}));
            }
        }
    }
    let warnings = if no_drops.len() == MAX_KILLS {
        json!([{"warning": "no loot dropped in five kills", "kills": no_drops}])
    } else if !no_drops.is_empty() && no_drops.len() + skips.len() == MAX_KILLS {
        let skipped: Vec<_> = skips
            .iter()
            .map(|skip| json!({"target": skip["target"], "template": skip["template"]}))
            .collect();
        json!([{"warning": "no loot dropped in five attempts", "kills": no_drops, "skipped": skipped}])
    } else {
        json!([])
    };
    if let Some(fields) = result.measured.as_object_mut() {
        if kills.is_empty() && skips.len() == MAX_KILLS {
            fields.insert(
                "error".into(),
                json!("every monster tried was skipped: the client could not reach it"),
            );
        }
        fields.insert("prepared".into(), json!(prepared));
        fields.insert("spawn_area".into(), json!(spawn_area));
        fields.insert("kills".into(), json!(kills));
        fields.insert("skipped".into(), json!(skips));
        fields.insert("warnings".into(), warnings);
    }
    result
}

#[derive(Default)]
struct LootObservation {
    outcome: Option<(DropOutcome, Instant)>,
    notices: Vec<LootNotice>,
    seconds_to_show: Option<f64>,
}

#[derive(Serialize)]
struct LootNotice {
    bundle: EntityId,
    corpse: Option<EntityId>,
}

impl LootObservation {
    fn bundle(&self) -> Option<EntityId> {
        self.outcome.and_then(|(outcome, _)| outcome.bundle)
    }

    fn notice(&self, target: EntityId) -> Option<&LootNotice> {
        self.notices
            .iter()
            .find(|notice| Some(notice.bundle) == self.bundle() || notice.corpse == Some(target))
    }

    fn sample(
        &mut self,
        outcomes: &mut Receiver<DropOutcome>,
        front: &FrontRuntime,
        zone: u16,
        target: EntityId,
        now: Instant,
    ) -> Result<()> {
        while self.outcome.is_none() {
            match outcomes.try_recv() {
                Ok(outcome) if outcome.zone == zone && outcome.victim == target => {
                    self.outcome = Some((outcome, now));
                }
                Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => return Err("embedded server drop outcome feed closed".into()),
            }
        }
        if self.seconds_to_show.is_none()
            && let Some((outcome, observed)) = self.outcome
            && now.duration_since(observed) <= LOOT_TIMEOUT
            && let Some(bundle) = outcome.bundle
            && front
                .world_entities()
                .and_then(|store| store.get(bundle))
                .is_some_and(|entity| entity.kind == Kind::Item)
        {
            self.seconds_to_show = Some(now.duration_since(observed).as_secs_f64());
        }
        Ok(())
    }

    fn waiting_after_death(&self, now: Instant, deadline: Instant, target: EntityId) -> bool {
        match self.outcome {
            None => now < deadline,
            Some((outcome, observed)) => {
                outcome.bundle.is_some()
                    && now < observed + LOOT_TIMEOUT
                    && (self.seconds_to_show.is_none() || self.notice(target).is_none())
            }
        }
    }
}

fn fight(
    live: &mut Live<'_>,
    target: EntityId,
    distance: f32,
    skipped: &BTreeSet<EntityId>,
    qualifies: &dyn Fn(u32) -> bool,
    outcomes: &mut Receiver<DropOutcome>,
) -> Result<(Reading, End)> {
    let own_id = own(&live.front)?.id;
    let monster = |front: &FrontRuntime, target: EntityId| -> Result<_> {
        let monster = front
            .world_entities()
            .and_then(|store| store.get(target))
            .ok_or("the client sees no live monster")?;
        Ok((monster.template, monster.hp_pct, monster.traits.reach_radius))
    };
    let (template, initial_hp, reach_radius) = monster(&live.front, target)?;
    let zone = live
        .front
        .world_player()
        .ok_or("no world character for combat")?
        .zone;
    live.link.borrow_mut().take_world_sample();
    let sent_before = live.link.borrow().sent_attacks();
    let mut selecting = TargetSelection::default();
    let input = select_target(live, target, skipped, qualifies, &mut selecting);
    let context =
        json!({"zone": zone, "target": target, "template": template, "initial_distance_metres": distance});
    let (adopted, input) = match input {
        Ok(adopted) => (adopted, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let (target, distance) = adopted.unwrap_or((target, distance));
    if let Some(failed) = selection_failure(target, live.front.world_target(), &selecting, input, context) {
        return Ok((
            failed,
            End::Fought {
                died: false,
                outcome: None,
            },
        ));
    }
    let (template, initial_hp, reach_radius) = match adopted {
        Some(_) => monster(&live.front, target)?,
        None => (template, initial_hp, reach_radius),
    };
    if live
        .front
        .world_controls
        .as_ref()
        .is_some_and(|controls| controls.mover.running)
    {
        press_action(live, "toggle_run")?;
    }
    // Click-to-move views can chase a selected monster during auto-attack.
    let mut chase = can_chase(&live.front);
    if !chase && binding(&live.front.content.profile, "next_view").is_ok() {
        for _ in 0..4 {
            press_action(live, "next_view")?;
            chase = can_chase(&live.front);
            if chase {
                break;
            }
        }
    }
    let forward = (!chase)
        .then(|| binding(&live.front.content.profile, "move_forward"))
        .transpose()?;
    let start = Instant::now();
    let deadline = start + KILL_TIMEOUT;
    let mut unreachable = UnreachableWatch::new(
        live.front.world_unreachable_reports(),
        live.link.borrow().sent_attacks(),
    );
    press_action(live, "auto_attack")?;
    let mut walking = false;
    let mut struck = false;
    let mut closest = distance;
    let mut max_damage = 0;
    let mut lowest_hp = initial_hp;
    let mut death_at = None;
    let mut loot = LootObservation::default();
    let mut correction_count = 0;
    let mut last_correction = None;
    let mut moving_after_strike = false;
    let mut frames = 0;
    let mut error = None;
    let mut skip = None;
    let mut now = Instant::now();
    while if death_at.is_some() {
        loot.waiting_after_death(now, deadline, target)
    } else {
        now < deadline
    } {
        if let Some(chord) = &forward {
            if !walking && frames == (RATE / 2.0) as usize {
                queue_chord(live, chord, ButtonState::Pressed)?;
                walking = true;
            } else if walking && struck {
                queue_chord(live, chord, ButtonState::Released)?;
                walking = false;
            }
        }
        let frame = paced_frame(live);
        now = Instant::now();
        frames += 1;
        if chase && struck && death_at.is_none() {
            moving_after_strike |= live
                .front
                .world_controls()
                .is_some_and(|controls| controls.mover.mode != cs_world::movement::Mode::Stopped);
        }
        let mut separation = None;
        if let Some(store) = live.front.world_entities()
            && let (Some(player), Some(monster)) = (store.own_entity(), store.get(target))
        {
            let delta = player.motion.displayed.position - monster.motion.displayed.position;
            let metres = delta.x.hypot(delta.z);
            closest = closest.min(metres);
            separation = Some(metres);
        }
        for message in live.link.borrow_mut().take_world_sample() {
            match message {
                ServerMessage::AttackResult {
                    attacker,
                    target: victim,
                    damage,
                    target_hp_pct,
                    ..
                } if attacker == own_id && victim == target => {
                    struck = true;
                    max_damage = max_damage.max(damage);
                    lowest_hp = lowest_hp.min(target_hp_pct);
                }
                ServerMessage::Death { id, .. } if id == target => {
                    death_at.get_or_insert(now);
                }
                ServerMessage::LootAvailable { bundle, corpse } => {
                    loot.notices.push(LootNotice { bundle, corpse });
                }
                ServerMessage::MoveCorrection {
                    seq,
                    position,
                    heading,
                } => {
                    correction_count += 1;
                    last_correction = Some(json!({"seq": seq, "position": position, "heading": heading}));
                }
                _ => {}
            }
        }
        let sampled = loot.sample(outcomes, &live.front, zone, target, now);
        if let Err(failure) = frame.and(sampled) {
            error = Some(failure.to_string());
            break;
        }
        // Q-1990, Q-1991: 10 s without progress after the client reported the target cannot be reached skips it.
        let reports = live.front.world_unreachable_reports();
        let requests = live.link.borrow().sent_attacks();
        if let Some(waited) = unreachable.frame(reports, requests, separation, now)
            && death_at.is_none()
        {
            skip = Some(waited);
            break;
        }
    }
    let cleanup = stop_fight(live, forward.as_ref().filter(|_| walking));
    let error = error.or_else(|| cleanup.err().map(|failure| failure.to_string()));
    let (outcome, template) = match loot.outcome {
        Some((outcome, _)) if outcome.bundle.is_some() => ("bundle", outcome.template),
        Some((outcome, _)) => ("no_drop", outcome.template),
        None => ("unobserved", template),
    };
    let server_outcome = loot.outcome.map(|(outcome, _)| outcome);
    let no_drop = server_outcome.is_some_and(|outcome| outcome.bundle.is_none());
    let died = death_at.is_some();
    let mut reading = Reading::new(
        error.is_none()
            && max_damage > 0
            && lowest_hp < initial_hp
            && died
            && (no_drop || loot.seconds_to_show.is_some()),
        json!({"zone": zone, "target": target, "template": template, "initial_distance_metres": distance, "max_damage": max_damage,
        "attack_requests": live.link.borrow().sent_attacks().saturating_sub(sent_before),
        "player_state": own(&live.front).ok().map(|player| player.state),
        "initial_hp_percent": initial_hp, "lowest_hp_percent": lowest_hp, "died": died,
        "outcome": outcome, "bundle": loot.bundle(), "bundle_shown": loot.seconds_to_show.is_some(),
        "seconds_to_show": loot.seconds_to_show, "loot_available": loot.notice(target),
        "loot_bundle": loot.notice(target).map(|notice| notice.bundle),
        "closest_distance_metres": closest, "chase_enabled": chase, "target_reach_radius": reach_radius,
        "move_corrections": correction_count, "last_move_correction": last_correction,
        "moving_after_strike": moving_after_strike, "selection": selecting,
        "seconds": death_at.unwrap_or(now).duration_since(start).as_secs_f64(), "error": error}),
    );
    if let Some(waited) = skip
        && error.is_none()
    {
        if let Some(fields) = reading.measured.as_object_mut() {
            fields.insert(
                "skipped".into(),
                json!({"reason": "the client reported the target cannot be reached, and in the 10 s after it sent no attack request and came no nearer",
                    "seconds_without_progress": waited.as_secs_f64(),
                    "unreachable_reports": unreachable.reports}),
            );
        }
        return Ok((reading, End::Skipped(target)));
    }
    Ok((
        reading,
        End::Fought {
            died,
            outcome: server_outcome,
        },
    ))
}

/// How long an attack may make no progress after the client reports its target cannot be reached before the step
/// skips that monster (Q-1990, Q-1991).
const UNREACHABLE_WAIT: Duration = Duration::from_secs(10);
/// A fall in the distance to the target this large or larger is progress, and restarts the wait (Q-1991).
const PROGRESS_METRES: f32 = 0.5;

/// Watches a fight for the client's report that the target cannot be reached (INP-063's `attack_unreachable`)
/// followed by no progress for [`UNREACHABLE_WAIT`] (TST-042 step 3, Q-1990, Q-1991): no attack request
/// (`AttackStart`), and the horizontal distance from the character to the target has not fallen by
/// [`PROGRESS_METRES`] or more since the report or the last such fall. Each such fall restarts the wait; a request
/// sent after a report, in the same frame or later, ends it; a later report starts it again.
#[derive(Debug)]
struct UnreachableWatch {
    /// The client's reports so far.
    reports: usize,
    /// The attack requests sent so far.
    requests: usize,
    /// When the wait started: the last report not yet followed by a request, or the last fall of the distance.
    since: Option<Instant>,
    /// The distance to the target when the wait started (or first known after it), which progress is measured from.
    from_metres: Option<f32>,
}

impl UnreachableWatch {
    /// Starts from the client's report and request counts before the fight.
    fn new(reports: usize, requests: usize) -> Self {
        Self {
            reports,
            requests,
            since: None,
            from_metres: None,
        }
    }

    /// Takes a frame's report and request counts and the distance to the target (when the client holds both) at
    /// `now`: how long the step has waited without progress, once that is [`UNREACHABLE_WAIT`] or more.
    fn frame(
        &mut self,
        reports: usize,
        requests: usize,
        metres: Option<f32>,
        now: Instant,
    ) -> Option<Duration> {
        let requested = requests != self.requests;
        self.requests = requests;
        if reports != self.reports {
            self.reports = reports;
            self.since = (!requested).then_some(now);
            self.from_metres = metres;
        } else if requested {
            self.since = None;
        } else if self.since.is_some()
            && let Some(metres) = metres
        {
            match self.from_metres {
                Some(from) if from - metres >= PROGRESS_METRES => {
                    self.since = Some(now);
                    self.from_metres = Some(metres);
                }
                None => self.from_metres = Some(metres),
                Some(_) => {}
            }
        }
        self.since
            .map(|since| now.duration_since(since))
            .filter(|waited| *waited >= UNREACHABLE_WAIT)
    }
}

/// How the attack step selected its target, recorded in each fight's reading as `selection` (TST-042), so that a
/// selection failure tells picking apart from input.
#[derive(Debug, Default, Serialize)]
struct TargetSelection {
    /// The target as the client held it before the selecting input: entity, kind, life, template and distance.
    target: Json,
    /// The selection before the selecting input.
    before: Json,
    /// Whether `target_nearest_enemy` was pressed: it is when the profile binds it and the target was not selected.
    key_pressed: bool,
    /// What `target_nearest_enemy` selected (`null` for nothing): its entity, kind, life, template and distance.
    key_selected: Json,
    /// Whether the kill fights what `target_nearest_enemy` selected in place of `target` (#83): the key, choosing by
    /// its own rule on a newer frame, selected another live monster the step may fight (a qualifying template, within
    /// 40 m, one the key may select), so no fallback click is made and the kill's `target` is the key's.
    adopted_key_target: bool,
    /// Whether the target's model had loaded when the fallback click was due (a placeholder is not picked); `null`
    /// when no click was due.
    model_loaded: Option<bool>,
    /// The frames the fallback click waited for the target's model, at most 20 s of them.
    model_wait_frames: usize,
    /// The target's projected point (its mid-height), which the fallback click presses when the pick search finds
    /// no point; `null` when the target had none.
    target_point: Option<[f32; 2]>,
    /// The points the pick search tried over the target's drawn box, in order, each with the UI window that would
    /// take a press there, the character a press there lands on and whether it selects it; `null` when the search
    /// could not run: the target was not drawn at the last draw (outside the view, culled by its detail levels or
    /// hidden).
    pick_candidates: Option<Vec<PressCandidate>>,
    /// Where the clicked point came from: `pick`, the first point where the world's pick selects the target, or
    /// `projected`, the target's projected point when the search found none; `null` when no click was made.
    point_source: Option<&'static str>,
    /// The point the fallback click pressed.
    click_point: Option<[f32; 2]>,
    /// Whether the fallback click was made.
    clicked: bool,
    /// The UI window under the click point, if any.
    window_under_cursor: Option<String>,
    /// Whether the click's press reached the world's handlers; `false` when a UI window took it.
    press_reached_world: Option<bool>,
    /// The selection after the click (`null` for nothing).
    after_click: Json,
}

/// TST-042 attacks the nearest monster: selects `target` with `target_nearest_enemy`, and when that selects another
/// entity or none, by a left click, recording each input's result in `selecting`. When the key selects another
/// monster the step may fight (`qualifies` its template), the kill fights that one instead (#83): it is returned,
/// with its distance. The click presses the first point over the target's drawn model where the world's own pick
/// selects it and no UI window takes the press, found on a fresh draw; when there is none, the target's projected
/// point.
fn select_target(
    live: &mut Live<'_>,
    target: EntityId,
    skipped: &BTreeSet<EntityId>,
    qualifies: &dyn Fn(u32) -> bool,
    selecting: &mut TargetSelection,
) -> Result<Option<(EntityId, f32)>> {
    let selected =
        |front: &FrontRuntime| matches!(front.world_target(), Some(Selection::Entity(id)) if id == target);
    selecting.target = entity_json(&live.front, target);
    selecting.before = selection_json(&live.front, live.front.world_target());
    if selected(&live.front) {
        return Ok(None);
    }
    if binding(&live.front.content.profile, "target_nearest_enemy").is_ok() {
        selecting.key_pressed = true;
        press_action(live, "target_nearest_enemy")?;
        let key = live.front.world_target();
        selecting.key_selected = selection_json(&live.front, key);
        if selected(&live.front) {
            return Ok(None);
        }
        let adopted = live.front.world_key_targets().and_then(|keys| {
            keys.adopt(target, key, |entity, distance| {
                fights(entity, distance, skipped, qualifies)
            })
        });
        if adopted.is_some() {
            selecting.adopted_key_target = true;
            return Ok(adopted);
        }
    }
    // A player clicks the model shown, not the placeholder before it loads, which a press does not pick.
    let deadline = Instant::now() + MODEL_TIMEOUT;
    while live.renderer.scene.entity_clips(target).is_none() && Instant::now() < deadline {
        paced_frame(live)?;
        selecting.model_wait_frames += 1;
    }
    selecting.model_loaded = Some(live.renderer.scene.entity_clips(target).is_some());
    selecting.target_point = live
        .front
        .world_entities()
        .and_then(|store| store.get(target))
        .and_then(|entity| live.renderer.scene.session_entity_point(entity));
    // The search, like the press, picks against the world as drawn (REF-033).
    let now = live.front.front_time().now;
    live.draw_for_press(now)?;
    let front = &live.front;
    let search = live
        .renderer
        .scene
        .session_entity_press_point(front, target, |cursor| {
            super::windows::hit_window(front, cursor).map(str::to_owned)
        });
    let picked = search.as_ref().and_then(|search| search.point);
    selecting.pick_candidates = search.map(|search| search.tried);
    let Some((point, source)) = picked
        .map(|point| (point, "pick"))
        .or_else(|| selecting.target_point.map(|point| (point, "projected")))
    else {
        return Ok(None);
    };
    selecting.point_source = Some(source);
    selecting.click_point = Some(point);
    let [x, y] = point.map(f64::from);
    let position = CursorPosition { x, y };
    selecting.window_under_cursor = super::windows::hit_window(&live.front, position).map(str::to_owned);
    selecting.clicked = true;
    selecting.press_reached_world = Some(click_world(live, position, MouseButton::Left)?);
    selecting.after_click = selection_json(&live.front, live.front.world_target());
    Ok(None)
}

/// The attack step's failed reading when the target selection did not select `target`, or its input failed: the
/// `context` fields, the `selection` record, and an error naming what each input did.
fn selection_failure(
    target: EntityId,
    selected: Option<Selection>,
    selecting: &TargetSelection,
    input: Option<String>,
    mut context: Json,
) -> Option<Reading> {
    if input.is_none() && selected == Some(Selection::Entity(target)) {
        return None;
    }
    let mut error = format!("nearest monster {target}, selected {selected:?}");
    let failed = input.is_some();
    if let Some(input) = input {
        error.push_str(&format!("; selecting input failed: {input}"));
    }
    if selecting.key_pressed {
        error.push_str(&format!(
            "; target_nearest_enemy selected {}",
            selecting.key_selected
        ));
    } else {
        error.push_str("; target_nearest_enemy not pressed");
    }
    if selecting.model_loaded == Some(false) {
        error.push_str(&format!(
            "; the target's model had not loaded after {} frames",
            selecting.model_wait_frames
        ));
    }
    let searched = match &selecting.pick_candidates {
        None => "the pick search could not run (the target was not drawn)".to_owned(),
        Some(tried) => format!("the pick search tried {} points", tried.len()),
    };
    match (selecting.click_point, selecting.press_reached_world) {
        (None, _) if failed => {}
        (None, _) => error.push_str(&format!(
            "; {searched} and found none, and the target had no projected point in the viewport"
        )),
        (Some([x, y]), reached) => {
            match selecting.point_source {
                Some("pick") => error.push_str(&format!(
                    "; clicked the point the world's pick selects the target at [{x:.1}, {y:.1}] ({searched})"
                )),
                _ => error.push_str(&format!(
                    "; {searched} and found none; clicked the target's point [{x:.1}, {y:.1}]"
                )),
            }
            match (reached, &selecting.window_under_cursor) {
                (Some(true), _) => error.push_str(", the press reached the world"),
                (Some(false), Some(window)) => error.push_str(&format!(
                    ", the press did not reach the world (window {window:?})"
                )),
                (Some(false), None) => error.push_str(", the press did not reach the world"),
                (None, _) => error.push_str(", the click did not complete"),
            }
            error.push_str(&format!("; selected after the click {}", selecting.after_click));
        }
    }
    if let Some(fields) = context.as_object_mut() {
        fields.insert("selection".into(), json!(selecting));
        fields.insert("error".into(), json!(error));
    }
    Some(Reading::new(false, context))
}

/// A selection for the target selection's record: `null` for none, an event object's id, or the entity's
/// [`entity_json`].
fn selection_json(front: &FrontRuntime, selection: Option<Selection>) -> Json {
    match selection {
        None => Json::Null,
        Some(Selection::Object(id)) => json!({"object": id}),
        Some(Selection::Entity(id)) => entity_json(front, id),
    }
}

/// An entity's id, kind, life and template and its distance from the player as displayed, or only its id when the
/// client no longer holds it.
fn entity_json(front: &FrontRuntime, id: EntityId) -> Json {
    let Some(store) = front.world_entities() else {
        return json!({"entity": id});
    };
    let Some(entity) = store.get(id) else {
        return json!({"entity": id});
    };
    let distance = store.own_entity().map(|own| {
        own.motion
            .displayed
            .position
            .distance(entity.motion.displayed.position)
    });
    json!({"entity": id, "kind": format!("{:?}", entity.kind), "life": format!("{:?}", entity.life),
        "template": entity.template, "distance_metres": distance})
}

fn stop_fight(live: &mut Live<'_>, forward: Option<&cs_profile::engine::controls::Chord>) -> Result<()> {
    if let Some(chord) = forward {
        queue_chord(live, chord, ButtonState::Released)?;
        paced_frame(live)?;
    }
    if live.front.world_auto_attack() {
        press_action(live, "auto_attack")?;
    }
    Ok(())
}

fn can_chase(front: &FrontRuntime) -> bool {
    front
        .world_controls()
        .is_some_and(|controls| controls.camera.click_to_move(&front.content.profile))
}

fn move_speed_stat(front: &FrontRuntime) -> Option<u32> {
    front.content.tables.get("stats")?.rows().find_map(|row| {
        (string(row, "key") == Some("move_speed"))
            .then(|| id(row))
            .flatten()
    })
}

fn received_stat(live: &Live<'_>, stat: Option<u32>) -> Option<i32> {
    live.link
        .borrow_mut()
        .take_world_sample()
        .into_iter()
        .filter_map(|message| {
            let ServerMessage::SelfStats { stats, .. } = message else {
                return None;
            };
            stats
                .into_iter()
                .find(|value| Some(u32::from(value.id)) == stat)
                .map(|value| value.value)
        })
        .next_back()
}

#[derive(Debug)]
struct SpeedSkill {
    id: u32,
    cast: Option<String>,
    release: Option<String>,
    percent: f32,
    add: f32,
}

fn first_speed_skill(front: &FrontRuntime, baseline: f32) -> Option<SpeedSkill> {
    let effects = front.content.tables.get("skill_effects")?;
    let mut neutral = None;
    for skill in front.content.tables.get("skills")?.rows() {
        let skill_id = id(skill)?;
        let mut percent = 1.0;
        let mut add = 0.0;
        let mut found = false;
        for effect in effects
            .find_prefix(&[KeyPart::U32(skill_id)])
            .filter_map(|index| effects.row(index))
        {
            if let Some(Value::List(modifiers)) = effect.get("mods") {
                for row in modifiers {
                    let Some(fields) = row.record_fields() else {
                        continue;
                    };
                    let fields: std::collections::BTreeMap<_, _> = fields.collect();
                    if !matches!(fields.get("value"), Some(Value::Str("move_speed"))) {
                        continue;
                    }
                    found = true;
                    if let Some(Value::UInt(amount)) = fields.get("percent") {
                        percent *= *amount as f32 / 100.0;
                    }
                    if let Some(Value::Int(amount)) = fields.get("add") {
                        add += *amount as f32;
                    }
                }
            }
        }
        if found {
            let skill = SpeedSkill {
                id: skill_id,
                cast: string(skill, "cast_action").map(str::to_owned),
                release: string(skill, "release_action").map(str::to_owned),
                percent,
                add,
            };
            if baseline * percent + add > baseline {
                return Some(skill);
            }
            if percent == 1.0 && add == 0.0 {
                neutral.get_or_insert(skill);
            }
        }
    }
    neutral
}

pub(super) fn speed_skill_classes(front: &FrontRuntime) -> Vec<u32> {
    let Some(skill) = first_speed_skill(front, 100.0) else {
        return Vec::new();
    };
    match front
        .content
        .tables
        .get("skills")
        .and_then(|table| table.get(skill.id)?.get("classes"))
    {
        Some(Value::List(classes)) => classes
            .iter()
            .filter_map(|class| match class {
                Value::UInt(class) => u32::try_from(*class).ok(),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn speed_skill(
    live: &mut Live<'_>,
    server: &Embedded,
    measured: &Measurements,
) -> Result<Reading> {
    let baseline = measured.stat.unwrap_or(100) as f32;
    let Some(skill) = first_speed_skill(&live.front, baseline) else {
        return Ok(Reading::new(
            true,
            json!({"applicable": false, "reason": "profile has no movement-speed skill"}),
        ));
    };
    let row = live
        .front
        .content
        .tables
        .get("skills")
        .and_then(|table| table.get(skill.id));
    let requirements = json!({
        "tree": row.and_then(|row| uint(row, "tree")),
        "page": row.and_then(|row| uint(row, "page")),
        "required": row.and_then(|row| uint(row, "required")),
        "character_class": live.front.hud.as_ref().map(|hud| hud.items.player.class),
        "character_level": live.front.hud.as_ref().map(|hud| hud.items.player.level),
    });
    let mut prepared = Vec::new();
    let skill_id = skill.id;
    let preparation = prepare::skill(live, server, skill_id, &mut prepared);
    let learned = matches!(preparation, Ok(true));
    let mut assignment = super::windows::SkillAssignment::default();
    let mut result = preparation
        .and_then(|_| measure_speed_skill(live, measured, skill, &mut assignment))
        .unwrap_or_else(Reading::error);
    // The cast opened the skills window; the windows step after this one starts with it closed.
    let closed = super::windows::close_skills(live);
    if let Some(fields) = result.measured.as_object_mut() {
        fields.insert(
            "skills_window_closed_by".into(),
            closed.map_or_else(
                |error| json!({"error": error.to_string()}),
                |method| json!(method),
            ),
        );
        fields.insert("skill".into(), json!(skill_id));
        fields.insert("requirements".into(), requirements);
        fields.insert("prepared".into(), json!(prepared));
        fields.insert("dismissed_boxes".into(), json!(assignment.dismissed_boxes));
        fields.insert("hotkey_assignment".into(), json!(assignment));
        if learned {
            fields.insert("learned".into(), json!(skill_id));
        }
    }
    Ok(result)
}

fn measure_speed_skill(
    live: &mut Live<'_>,
    measured: &Measurements,
    skill: SpeedSkill,
    assignment: &mut super::windows::SkillAssignment,
) -> Result<Reading> {
    // A box the preparation or the attack step's level change opened keeps the keys the step's input presses.
    super::windows::close_message_boxes(live, &mut assignment.dismissed_boxes)?;
    let stats_id = move_speed_stat(&live.front);
    let baseline_stat = live
        .front
        .hud
        .as_ref()
        .and_then(|hud| {
            let stat = u16::try_from(stats_id?).ok()?;
            hud.items.player.stats.get(&stat).copied()
        })
        .or(measured.stat);
    let baseline = baseline_stat.unwrap_or(100) as f32;
    let expected_stat = baseline * skill.percent + skill.add;
    let nominal_run_mps = MovementSettings::from_profile(&live.front.content.profile).run_speed;
    let mut baseline_heading = None;
    // Step 2's run is the baseline unless the move speed changed since, or that run stopped short or fell outside
    // its expected distance: then a slow baseline would count as part of the skill's rise.
    let baseline_mps = match measured.run_mps {
        Some(mps) if baseline == measured.stat.unwrap_or(100) as f32 => mps,
        _ => {
            let expected = nominal_run_mps * baseline / 100.0;
            // The attack step leaves the player facing wherever its fight ended, often towards more monsters; the
            // run turns to a clear heading first.
            let run = travel(live, true, RUN_SECONDS, expected)?;
            baseline_heading = run.heading;
            run.measured_metres / run.seconds
        }
    };
    let own_id = own(&live.front)?.id;
    let mut bindings = Bindings::new(Some(&live.front.content.profile), 0);
    let model = own(&live.front)?;
    let idle = bindings.authored_clips(model, "idle");
    let expected_clips: Vec<_> = skill
        .cast
        .iter()
        .chain(skill.release.iter())
        .flat_map(|action| bindings.authored_clips(model, action))
        .filter(|clip| !idle.contains(clip))
        .collect();
    let expected_mps = nominal_run_mps * expected_stat / 100.0;
    let expected_increase = nominal_run_mps * (expected_stat - baseline) / 100.0;
    live.link.borrow_mut().take_world_sample();
    let chord = super::windows::cast_skill(live, skill.id, assignment);
    let mut cast_clip = None;
    // A skill that binds no cast or release clip (an instant non-melee cast, Q-1105) has none to play.
    let clip_free = expected_clips.is_empty();
    let mut received = None;
    let mut skill_reply = None;
    let mut cast_seen = false;
    let mut cast_frames = Vec::new();
    let mut previous = own(&live.front)?.motion.displayed.position;
    let mut confirmed_cooldown = None;
    for frame in 0..(RATE * 8.0) as usize {
        let Ok(chord) = &chord else { break };
        paced_frame(live)?;
        if frame == 0 {
            queue_chord(live, chord, ButtonState::Released)?;
        }
        for message in live.link.borrow_mut().take_world_sample() {
            match message {
                ServerMessage::SkillCastStart {
                    caster, skill: id, ..
                } if caster == own_id && id == skill.id => cast_seen = true,
                ServerMessage::SkillFire {
                    caster,
                    skill: id,
                    cooldown,
                    ..
                } if caster == own_id && id == skill.id => {
                    cast_seen = true;
                    confirmed_cooldown = cooldown;
                }
                ServerMessage::SelfStats { stats, .. } => {
                    received = stats
                        .into_iter()
                        .find(|value| Some(u32::from(value.id)) == stats_id)
                        .map(|value| value.value)
                        .or(received);
                }
                ServerMessage::SkillFailed { skill: id, code, .. } if id == skill.id => {
                    skill_reply = Some(format!("{code:?}"))
                }
                _ => {}
            }
        }
        if let Some((main, upper)) = live.renderer.scene.entity_clips(own_id)
            && let Some(clip) = std::iter::once(main)
                .chain(upper)
                .find(|clip| expected_clips.contains(clip))
        {
            cast_clip = Bindings::loaded_clip_name(own(&live.front)?, clip).map(str::to_owned);
        }
        let sample = speed_frame(&live.front, &mut previous)?;
        cast_frames.push(sample);
        if received.is_some_and(|value| value as f32 > baseline) && (clip_free || cast_clip.is_some()) {
            break;
        }
    }
    let mut held_after_buff = Vec::new();
    let mut run_frames = Vec::new();
    let mut run_corrections = 0;
    let mut corrected_runs = Vec::new();
    let mut run_heading = None;
    // #77: a run that stops short is measured again along another clear heading, as a corrected one is; the last
    // run's stop is reported as `blocked_at`, apart from its speed.
    let mut blocked_runs = Vec::new();
    let mut run_stops = Vec::new();
    let mut blocked_at = None;
    let buff_seen =
        received.is_some_and(|value| value as f32 > baseline) && (clip_free || cast_clip.is_some());
    if buff_seen {
        // A main cast stops movement at prepare (SKC-051). The stat can arrive while
        // the cast or a movement lock from its effects is still active (INP-088).
        for _ in 0..(RATE * 8.0) as usize {
            if !movement_held(&live.front)? {
                break;
            }
            paced_frame(live)?;
            held_after_buff.push(speed_frame(&live.front, &mut previous)?);
        }
        if !movement_held(&live.front)? {
            set_run(live, true)?;
            let forward = binding(&live.front.content.profile, "move_forward")?;
            // As in step 2, a window the server corrected is measured again.
            for attempt in 1..=MEASURE_ATTEMPTS {
                run_heading = Some(heading::face_clear_heading(
                    live,
                    expected_mps * f32::from(RUN_SECONDS),
                    &run_stops,
                )?);
                run_frames.clear();
                run_corrections = 0;
                take_corrections(live);
                let mut watch = heading::StopWatch::default();
                queue_chord(live, &forward, ButtonState::Pressed)?;
                previous = own(&live.front)?.motion.displayed.position;
                for _ in 0..(RATE * f64::from(RUN_SECONDS)) as usize {
                    paced_frame(live)?;
                    let frame = speed_frame(&live.front, &mut previous)?;
                    let corrections = take_corrections(live);
                    let facing = live
                        .front
                        .world_controls()
                        .ok_or("world controls unavailable")?
                        .mover
                        .heading;
                    watch.frame(
                        frame.metres,
                        frame.movement_held || frame.casting || frame.rooted,
                        corrections,
                        previous,
                        facing,
                    );
                    run_frames.push(frame);
                    run_corrections += corrections;
                }
                queue_chord(live, &forward, ButtonState::Released)?;
                paced_frame(live)?;
                blocked_at = watch.stop();
                if (run_corrections == 0 && blocked_at.is_none()) || attempt == MEASURE_ATTEMPTS {
                    break;
                }
                let (metres, seconds) = distance_and_time(run_frames.iter());
                if let Some(stop) = blocked_at {
                    run_stops.push(stop);
                    blocked_runs.push(
                        json!({"metres": metres, "seconds": seconds, "move_corrections": run_corrections,
                        "blocked_at": stop, "run_heading": run_heading}),
                    );
                } else {
                    corrected_runs.push(
                        json!({"metres": metres, "seconds": seconds, "move_corrections": run_corrections}),
                    );
                }
            }
        }
    }
    // A run that stopped short is measured up to its stop: the stop is `blocked_at`, not a slower speed.
    let until_stop = blocked_at.map_or(run_frames.len(), |stop| stop.frame);
    let (metres, seconds) = distance_and_time(run_frames.iter().take(until_stop));
    let (moving_metres, moving_seconds) = distance_and_time(run_frames.iter().filter(|frame| frame.moving()));
    let speed = (seconds > 0.0).then(|| metres / seconds);
    let steady_speed = (moving_seconds > 0.0).then(|| moving_metres / moving_seconds);
    let still = run_frames.iter().filter(|frame| !frame.moving()).count();
    Ok(Reading::new(
        expected_stat > baseline
            && cast_seen
            && buff_seen
            && blocked_at.is_none()
            && speed.is_some_and(|speed| {
                within(speed, expected_mps) && within(speed - baseline_mps, expected_increase)
            }),
        json!({"cast_action": skill.cast, "release_action": skill.release, "played_clip": cast_clip,
        "skill_confirmed": cast_seen, "confirmed_cooldown_seconds": confirmed_cooldown,
        "input_error": chord.err().map(|error| error.to_string()),
        "skill_reply": skill_reply, "baseline_move_speed": baseline_stat, "self_stats_move_speed": received,
        "expected_move_speed": expected_stat, "baseline_mps": baseline_mps, "expected_mps": expected_mps,
        "measured_mps": speed, "steady_mps": steady_speed, "still_frames": still,
        "held_after_buff_frames": held_after_buff.len(), "cast_frames": cast_frames,
        "held_after_buff": held_after_buff, "run_frames": run_frames, "run_move_corrections": run_corrections,
        "corrected_runs": corrected_runs, "run_heading": run_heading, "baseline_heading": baseline_heading,
        "blocked_at": blocked_at, "blocked_runs": blocked_runs}),
    ))
}

#[derive(Serialize)]
struct SpeedFrame {
    dt: f32,
    metres: f32,
    speed_factor: f32,
    casting: bool,
    rooted: bool,
    movement_held: bool,
}

impl SpeedFrame {
    fn moving(&self) -> bool {
        self.metres > 0.0001
    }
}

fn movement_held(front: &FrontRuntime) -> Result<bool> {
    let mover = &front.world_controls().ok_or("world controls unavailable")?.mover;
    let locks = mover.locks;
    Ok(locks.casting
        || locks.rooted
        || locks.stunned
        || locks.dead
        || locks.awaiting_placement
        || locks.merchant
        || mover.form.move_locked)
}

fn speed_frame(front: &FrontRuntime, previous: &mut Vec3) -> Result<SpeedFrame> {
    let controls = front.world_controls().ok_or("world controls unavailable")?;
    let position = own(front)?.motion.displayed.position;
    let delta = position - *previous;
    *previous = position;
    Ok(SpeedFrame {
        dt: front.front_time().dt,
        metres: delta.x.hypot(delta.z),
        speed_factor: controls.speed_factor(),
        casting: controls.mover.locks.casting,
        rooted: controls.mover.locks.rooted,
        movement_held: movement_held(front)?,
    })
}

fn distance_and_time<'a>(frames: impl Iterator<Item = &'a SpeedFrame>) -> (f32, f32) {
    frames.fold((0.0, 0.0), |(metres, seconds), frame| {
        (metres + frame.metres, seconds + frame.dt)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: [&str; 15] = [
        "target",
        "before",
        "key_pressed",
        "key_selected",
        "adopted_key_target",
        "model_loaded",
        "model_wait_frames",
        "target_point",
        "pick_candidates",
        "point_source",
        "click_point",
        "clicked",
        "window_under_cursor",
        "press_reached_world",
        "after_click",
    ];

    fn context() -> Json {
        json!({"zone": 21, "target": 277, "template": 1, "initial_distance_metres": 9.5})
    }

    fn monster(id: EntityId, life: &str) -> Json {
        json!({"entity": id, "kind": "Monster", "life": life, "template": 1, "distance_metres": 4.0})
    }

    /// Q-1990, Q-1991: the client's `attack_unreachable` report followed by 10 s with no attack request while the
    /// character stands 12 m from the target skips it; a request after the report, in its frame or later, ends the
    /// wait, and a later report starts it again.
    #[test]
    fn q1990_tst_042_unreachable_target_without_a_request_for_ten_seconds_is_skipped() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        const STILL: Option<f32> = Some(12.0);
        // Two reports and three requests before the fight.
        let mut watch = UnreachableWatch::new(2, 3);
        assert_eq!(watch.frame(2, 3, STILL, at(0.0)), None);
        // Switch-on reports the target cannot be reached; nothing goes out.
        assert_eq!(watch.frame(3, 3, STILL, at(0.5)), None);
        assert_eq!(watch.frame(3, 3, STILL, at(10.4)), None);
        assert_eq!(
            watch.frame(3, 3, STILL, at(10.5)),
            Some(Duration::from_secs(10)),
            "10 s after the report"
        );
        assert!(watch.frame(3, 3, STILL, at(12.0)).is_some());

        // An attack request within the 10 s ends the wait for good.
        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(1, 0, STILL, at(0.0)), None);
        assert_eq!(watch.frame(1, 1, STILL, at(9.0)), None);
        assert_eq!(watch.frame(1, 1, STILL, at(30.0)), None);
        // A new report starts it again.
        assert_eq!(watch.frame(2, 1, STILL, at(31.0)), None);
        assert_eq!(watch.frame(2, 1, STILL, at(40.9)), None);
        assert!(watch.frame(2, 1, STILL, at(41.0)).is_some());

        // A request in the report's own frame (an automatic skill attack sends one at switch-on) counts.
        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(1, 1, STILL, at(0.0)), None);
        assert_eq!(watch.frame(1, 1, STILL, at(20.0)), None);

        // No report, no skip, however long no request goes out.
        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(0, 0, STILL, at(59.0)), None);
    }

    /// Q-1991: a character walking toward the target at walk speed (1.5 m/s) after `attack_unreachable` at
    /// switch-on makes progress, so it is not skipped however long the approach takes; once it stops coming nearer,
    /// the 10 s run from its last fall of 0.5 m or more.
    #[test]
    fn q1991_tst_042_walking_toward_an_unreachable_target_is_not_skipped() {
        let start = Instant::now();
        let mut watch = UnreachableWatch::new(0, 0);
        // 30 m away at switch-on, walking in at 1.5 m/s, a frame each 1/30 s, for 18 s.
        let frames = 18 * 30;
        for frame in 0..=frames {
            let seconds = f64::from(frame) / 30.0;
            let metres = 30.0 - 1.5 * seconds as f32;
            let now = start + Duration::from_secs_f64(seconds);
            assert_eq!(
                watch.frame(1, 0, Some(metres), now),
                None,
                "skipped at {seconds:.2} s, {metres:.2} m away"
            );
        }
        // It stops 3 m away, short of its reach, and stands: skipped 10 s after its last fall of 0.5 m.
        let last_fall = watch.since.unwrap();
        let stop = start + Duration::from_secs(18);
        assert_eq!(watch.frame(1, 0, Some(3.0), stop + Duration::from_secs(1)), None);
        assert_eq!(
            watch.frame(1, 0, Some(3.0), last_fall + Duration::from_millis(9_990)),
            None
        );
        assert_eq!(
            watch.frame(1, 0, Some(3.0), last_fall + UNREACHABLE_WAIT),
            Some(UNREACHABLE_WAIT)
        );
    }

    /// Q-1991: standing still, or creeping in by less than 0.5 m over the 10 s, is no progress: skipped as before.
    #[test]
    fn q1991_tst_042_standing_or_creeping_under_half_a_metre_is_skipped() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        for (label, end_metres) in [("standing", 8.0_f32), ("creeping", 7.6)] {
            let mut watch = UnreachableWatch::new(0, 0);
            assert_eq!(watch.frame(1, 0, Some(8.0), at(0.0)), None, "{label}");
            for step in 1..100 {
                let seconds = f64::from(step) / 10.0;
                let metres = 8.0 - (8.0 - end_metres) * seconds as f32 / 10.0;
                assert_eq!(
                    watch.frame(1, 0, Some(metres), at(seconds)),
                    None,
                    "{label} at {seconds} s"
                );
            }
            assert_eq!(
                watch.frame(1, 0, Some(end_metres), at(10.0)),
                Some(UNREACHABLE_WAIT),
                "{label}"
            );
        }
        // Without the target's distance (the client no longer holds it) nothing counts as progress either.
        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(1, 0, None, at(0.0)), None);
        assert_eq!(watch.frame(1, 0, None, at(10.0)), Some(UNREACHABLE_WAIT));
    }

    /// Q-1991: a fall of exactly 0.5 m restarts the 10 s; a fall of 0.49 m does not.
    #[test]
    fn q1991_tst_042_a_half_metre_fall_restarts_the_wait() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(1, 0, Some(10.0), at(0.0)), None);
        assert_eq!(watch.frame(1, 0, Some(9.5), at(6.0)), None);
        // 10 s after the report, but only 4 s after the 0.5 m fall.
        assert_eq!(watch.frame(1, 0, Some(9.5), at(10.0)), None);
        assert_eq!(watch.frame(1, 0, Some(9.5), at(15.9)), None);
        assert_eq!(watch.frame(1, 0, Some(9.5), at(16.0)), Some(UNREACHABLE_WAIT));

        let mut watch = UnreachableWatch::new(0, 0);
        assert_eq!(watch.frame(1, 0, Some(10.0), at(0.0)), None);
        assert_eq!(watch.frame(1, 0, Some(9.51), at(6.0)), None);
        assert_eq!(watch.frame(1, 0, Some(9.51), at(10.0)), Some(UNREACHABLE_WAIT));
    }

    fn kill(target: EntityId, bundle: Option<EntityId>) -> Attempt {
        Attempt {
            reading: Reading::new(true, json!({"target": target, "template": 1, "died": true})),
            end: End::Fought {
                died: true,
                outcome: Some(DropOutcome {
                    zone: 1,
                    victim: target,
                    template: 1,
                    bundle,
                }),
            },
            prepared: Vec::new(),
            area: None,
        }
    }

    fn skip(target: EntityId) -> Attempt {
        Attempt {
            reading: Reading::new(
                false,
                json!({"target": target, "template": 2, "died": false, "skipped": {"seconds_without_progress": 10.0}}),
            ),
            end: End::Skipped(target),
            prepared: Vec::new(),
            area: None,
        }
    }

    /// Q-1990: a skipped monster is not taken again (the next attempt is given it as skipped), and the skip counts
    /// against the 5 attempts: four kills without a drop and one skip pass with the warning naming both.
    #[test]
    fn q1990_tst_042_skipped_monster_counts_against_the_five_and_the_next_is_taken() {
        let mut given = Vec::new();
        let reading = attempts(|index, skipped| {
            given.push(skipped.clone());
            match index {
                1 => skip(41),
                index => kill(50 + index as EntityId, None),
            }
        });
        assert_eq!(given.len(), MAX_KILLS, "the skip used one of the 5 attempts");
        assert!(given[..2].iter().all(BTreeSet::is_empty), "{given:?}");
        assert!(
            given[2..].iter().all(|skipped| skipped == &BTreeSet::from([41])),
            "{given:?}"
        );
        assert!(reading.passed, "{:#}", reading.measured);
        let measured = &reading.measured;
        assert_eq!(measured["kills"].as_array().map(Vec::len), Some(4));
        assert_eq!(measured["skipped"].as_array().map(Vec::len), Some(1));
        assert_eq!(measured["skipped"][0]["target"], 41);
        assert_eq!(
            measured["warnings"],
            json!([{"warning": "no loot dropped in five attempts",
                "kills": [{"target": 50, "template": 1}, {"target": 52, "template": 1}, {"target": 53, "template": 1},
                    {"target": 54, "template": 1}],
                "skipped": [{"target": 41, "template": 2}]}])
        );

        // A skip, then a kill with a drop: the step passes on the kill without a warning.
        let reading = attempts(|index, _| if index == 0 { skip(7) } else { kill(8, Some(90)) });
        assert!(reading.passed, "{:#}", reading.measured);
        assert_eq!(reading.measured["target"], 8);
        assert_eq!(reading.measured["warnings"], json!([]));

        // Every attempt skipped: no kill to check, the step fails.
        let mut calls = 0;
        let reading = attempts(|index, skipped| {
            calls += 1;
            assert_eq!(skipped.len(), index);
            skip(100 + index as EntityId)
        });
        assert_eq!(calls, MAX_KILLS);
        assert!(!reading.passed, "{:#}", reading.measured);
        assert_eq!(reading.measured["skipped"].as_array().map(Vec::len), Some(5));
        assert!(reading.measured["error"].is_string(), "{:#}", reading.measured);
    }

    fn selection_fields(reading: &Reading) -> Vec<&str> {
        let mut fields: Vec<_> = reading.measured["selection"]
            .as_object()
            .map(|fields| fields.keys().map(String::as_str).collect())
            .unwrap_or_default();
        fields.sort_unstable();
        fields
    }

    /// Issue diagnostics (TST-042): a target selection that ends on another entity fails the attack step with what
    /// `target_nearest_enemy` selected, the target's projected point, where the click's press went and the selection
    /// after it, in the error text and in the reading's `selection` record beside the step's other fields.
    #[test]
    fn tst_042_failed_selection_names_the_key_point_press_and_result() {
        let selecting = TargetSelection {
            target: monster(277, "Alive"),
            before: monster(276, "Dying"),
            key_pressed: true,
            key_selected: monster(281, "Alive"),
            adopted_key_target: false,
            model_loaded: Some(true),
            model_wait_frames: 3,
            target_point: Some([512.25, 300.5]),
            pick_candidates: Some(vec![PressCandidate {
                point: [512.0, 310.0],
                window: None,
                lands_on: None,
                selects: false,
            }]),
            point_source: Some("projected"),
            click_point: Some([512.25, 300.5]),
            clicked: true,
            window_under_cursor: None,
            press_reached_world: Some(true),
            after_click: Json::Null,
        };
        let reading = selection_failure(277, None, &selecting, None, context()).expect("a failed selection");
        assert!(!reading.passed);
        let mut expected = FIELDS.to_vec();
        expected.sort_unstable();
        assert_eq!(selection_fields(&reading), expected);
        let measured = &reading.measured;
        for (field, value) in context().as_object().into_iter().flatten() {
            assert_eq!(&measured[field.as_str()], value, "{field}");
        }
        let selection = &measured["selection"];
        assert_eq!(selection["key_selected"]["entity"], 281);
        assert_eq!(selection["key_selected"]["life"], "Alive");
        assert_eq!(selection["model_loaded"], true);
        assert_eq!(selection["model_wait_frames"], 3);
        assert_eq!(selection["target_point"], json!([512.25, 300.5]));
        assert_eq!(
            selection["pick_candidates"],
            json!([{"point": [512.0, 310.0], "window": null, "lands_on": null, "selects": false}])
        );
        assert_eq!(selection["point_source"], "projected");
        assert_eq!(selection["click_point"], json!([512.25, 300.5]));
        assert_eq!(selection["press_reached_world"], true);
        assert_eq!(selection["after_click"], Json::Null);
        let error = measured["error"].as_str().unwrap_or_default();
        for part in [
            "nearest monster 277, selected None",
            r#"target_nearest_enemy selected {"distance_metres":4.0,"entity":281,"kind":"Monster","life":"Alive","template":1}"#,
            "the pick search tried 1 points and found none; clicked the target's point [512.2, 300.5], the press reached the world",
            "selected after the click null",
        ] {
            assert!(error.contains(part), "{part:?} missing from {error:?}");
        }
        assert!(!error.contains("had not loaded"), "{error}");
    }

    /// A press a UI window took names the window, and a model still loading is named; a target with no projected
    /// point says so; a selection that ends on the target passes, unless its input failed.
    #[test]
    fn tst_042_failed_selection_tells_a_taken_press_and_a_missing_point() {
        let taken = TargetSelection {
            model_loaded: Some(false),
            model_wait_frames: 600,
            target_point: Some([10.0, 20.0]),
            point_source: Some("projected"),
            click_point: Some([10.0, 20.0]),
            clicked: true,
            window_under_cursor: Some("task_bar".into()),
            press_reached_world: Some(false),
            ..TargetSelection::default()
        };
        let reading = selection_failure(277, None, &taken, None, context()).expect("a failed selection");
        let error = reading.measured["error"].as_str().unwrap_or_default();
        assert!(error.contains("target_nearest_enemy not pressed"), "{error}");
        assert!(
            error.contains("the target's model had not loaded after 600 frames"),
            "{error}"
        );
        assert!(
            error.contains(r#"the press did not reach the world (window "task_bar")"#),
            "{error}"
        );
        assert_eq!(reading.measured["selection"]["window_under_cursor"], "task_bar");

        let pointless = TargetSelection {
            key_pressed: true,
            key_selected: monster(281, "Alive"),
            ..TargetSelection::default()
        };
        let reading = selection_failure(277, Some(Selection::Entity(281)), &pointless, None, context())
            .expect("a failed selection");
        let error = reading.measured["error"].as_str().unwrap_or_default();
        assert!(error.contains("selected Some(Entity(281))"), "{error}");
        assert!(
            error.contains(
                "the pick search could not run (the target was not drawn) and found none, and the target had no \
                 projected point"
            ),
            "{error}"
        );
        assert_eq!(reading.measured["selection"]["clicked"], false);
        assert_eq!(reading.measured["selection"]["target_point"], Json::Null);

        let selected = Some(Selection::Entity(277));
        assert!(selection_failure(277, selected, &TargetSelection::default(), None, context()).is_none());
        let reading = selection_failure(
            277,
            selected,
            &TargetSelection::default(),
            Some("connection lost".into()),
            context(),
        )
        .expect("a failed input");
        let error = reading.measured["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("selecting input failed: connection lost"),
            "{error}"
        );
        assert!(!error.contains("no projected point"), "{error}");
    }

    /// TST-042: a click on the point the pick search found names that source, the point and the points tried; a
    /// search that ran and found none before a projected click says how many points it tried.
    #[test]
    fn tst_042_failed_selection_names_the_pick_point_and_its_search() {
        let candidate = |point: [f32; 2], lands_on: Option<EntityId>| PressCandidate {
            point,
            window: None,
            lands_on,
            selects: lands_on.is_some(),
        };
        let picked = TargetSelection {
            target_point: Some([500.0, 200.0]),
            pick_candidates: Some(vec![
                candidate([500.0, 260.0], Some(281)),
                candidate([500.0, 280.0], Some(277)),
            ]),
            point_source: Some("pick"),
            click_point: Some([500.0, 280.0]),
            clicked: true,
            press_reached_world: Some(true),
            ..TargetSelection::default()
        };
        let reading = selection_failure(277, None, &picked, None, context()).expect("a failed selection");
        let error = reading.measured["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(
                "clicked the point the world's pick selects the target at [500.0, 280.0] (the pick search tried 2 \
                 points), the press reached the world"
            ),
            "{error}"
        );
        let selection = &reading.measured["selection"];
        assert_eq!(selection["point_source"], "pick");
        assert_eq!(selection["click_point"], json!([500.0, 280.0]));
        assert_eq!(selection["target_point"], json!([500.0, 200.0]));
        assert_eq!(selection["pick_candidates"][0]["lands_on"], 281);
        assert_eq!(selection["pick_candidates"][1]["lands_on"], 277);
        assert_eq!(selection["pick_candidates"][1]["selects"], true);

        let projected = TargetSelection {
            point_source: Some("projected"),
            pick_candidates: Some(Vec::new()),
            ..picked
        };
        let reading = selection_failure(277, None, &projected, None, context()).expect("a failed selection");
        let error = reading.measured["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(
                "the pick search tried 0 points and found none; clicked the target's point [500.0, 280.0]"
            ),
            "{error}"
        );
    }

    fn run_window(
        measured_metres: f32,
        move_corrections: usize,
        blocked_at: Option<heading::RunStop>,
    ) -> Travel {
        Travel {
            action: "run",
            seconds: 5.0,
            expected_metres: 22.5,
            measured_metres,
            frames: 150,
            mismatched_frames: 0,
            expected_clips: Vec::new(),
            measured_clips: BTreeSet::new(),
            move_corrections,
            heading: None,
            blocked_at,
            corrected_attempts: Vec::new(),
            blocked_attempts: Vec::new(),
        }
    }

    /// A run that moves for a frame, then stands although nothing holds it.
    fn stop() -> heading::RunStop {
        let mut watch = heading::StopWatch::default();
        watch.frame(0.15, false, 0, Vec3::ZERO, 0.0);
        watch.frame(0.0, false, 0, Vec3::ZERO, 0.0);
        watch.stop().unwrap()
    }

    // TST-042 step 2: a window that stopped short with no correction, as a run held by something in its way, is
    // measured again, as a corrected one is; an unstopped, uncorrected window is the measurement.
    #[test]
    fn tst_042_a_walk_or_run_window_that_stopped_short_is_measured_again() {
        assert!(!run_window(22.5, 0, None).measure_again());
        assert!(run_window(22.5, 1, None).measure_again());
        assert!(run_window(17.1, 0, Some(stop())).measure_again());
    }

    // TST-042 step 4: step 2's run is the speed step's baseline only when it ran unstopped and covered its
    // expected distance; otherwise the speed step measures its own, so a slow baseline is no part of the rise.
    #[test]
    fn tst_042_the_speed_step_takes_only_a_full_unstopped_run_as_its_baseline() {
        let full = run_window(22.4, 0, None).baseline_mps().unwrap();
        assert!((full - 4.48).abs() < 1e-4, "{full}");
        assert_eq!(run_window(17.1, 0, None).baseline_mps(), None);
        assert_eq!(run_window(22.4, 0, Some(stop())).baseline_mps(), None);
    }
}
