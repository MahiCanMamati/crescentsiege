use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use cs_engine::assets::Result;
use cs_formats::{
    table::{RowRef, Value},
    zone_server::{Spawn, SpawnArea},
};
use cs_profile::engine::hud::HudSettings;
use cs_server::{content::ContentCheckReport, data::NpcKind};
use cs_storage::{CharId, GmLevel};
use cs_world::entities::EntityId;
use serde::Serialize;

use super::{
    Embedded, Live,
    heading::{RunMover, StandBlocks},
    motion::nearest_monster,
    paced_frame, uint,
};
use crate::session::{
    messages::{ClientMessage, ServerMessage},
    skills::SkillPointsReason,
};

const SPAWN_STANDOFF_METRES: f32 = 10.0;
const SPAWN_WAIT: Duration = Duration::from_secs(20);
/// The directions around a spawn centre the standoff tries when the point on the line is not clear (Q-1990).
const STANDOFF_DIRECTIONS: usize = 8;

#[derive(Serialize)]
pub(super) struct CommandResult {
    command: String,
    ok: bool,
    reply: String,
}

#[derive(Serialize)]
pub(super) struct MonsterSpawn {
    zone: u16,
    zone_file: String,
    spawn_index: usize,
    template: u32,
    template_level: u16,
    centre_xz: [f32; 2],
    distance_metres: f32,
    /// Where the session prepared from: the standoff point it chose and the points it checked (Q-1990).
    standoff: Option<Standoff>,
    /// Why the session spawned the monster, when it did: no clear standoff point, or no monster within 40 m 20 s
    /// after the `goto`.
    spawn_reason: Option<&'static str>,
}

/// A standoff point the preparation checked (Q-1990): its direction from the spawn centre (a heading, 0° along +z,
/// as the client's own), the point, whether it is clear, and its placed height and each test's result (Q-1992).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct StandoffCheck {
    pub direction_degrees: f32,
    pub point_xz: [f32; 2],
    /// Every test passed.
    pub clear: bool,
    #[serde(flatten)]
    pub tests: StandBlocks,
}

/// The preparation's standoff 10 m from a spawn centre (TST-042 step 3, Q-1990): the point on the line from the
/// character when it is clear, else the first clear one of 8 directions around the centre, 45° apart, starting
/// from the character's side; none when none is clear.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Standoff {
    /// The point chosen, or null when none is clear (the session spawns the monster).
    pub point_xz: Option<[f32; 2]>,
    /// The chosen point's direction from the centre.
    pub direction_degrees: Option<f32>,
    /// Whether the point on the line from the character was clear.
    pub line_point_clear: bool,
    /// Whether the zone's movement geometry was there to check the points against; without it the point on the
    /// line is taken unchecked.
    pub static_checked: bool,
    /// Each point checked, in order: the point on the line first, then the other directions.
    pub checks: Vec<StandoffCheck>,
}

/// Chooses the standoff [`SPAWN_STANDOFF_METRES`] from `centre` for a character at `from` (Q-1990): the point on the
/// line from the character, then the other of [`STANDOFF_DIRECTIONS`] directions around the centre, 45° apart, the
/// first being the character's side (the line's own direction, already checked) and turning the way the client's
/// headings increase (from +z towards +x, as `facing` and the mover's own radial probes step). `blocks` tests
/// whether a character can stand at a point (Q-1992); the first clear point is chosen. A character at the centre
/// itself takes the line along +z.
pub(super) fn standoff(
    centre: [f32; 2],
    from: [f32; 2],
    mut blocks: impl FnMut([f32; 2]) -> StandBlocks,
) -> Standoff {
    let [cx, cz] = centre;
    let (dx, dz) = (from[0] - cx, from[1] - cz);
    let distance = dx.hypot(dz);
    let (ux, uz) = if distance > 0.0 {
        (dx / distance, dz / distance)
    } else {
        (0.0, 1.0)
    };
    let mut checks = Vec::new();
    for index in 0..STANDOFF_DIRECTIONS {
        let (sin, cos) = (index as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        // The line's unit direction turned by index × 45° the way headings increase: facing(h + a).
        let (x, z) = (ux * cos + uz * sin, uz * cos - ux * sin);
        let point = [cx + x * SPAWN_STANDOFF_METRES, cz + z * SPAWN_STANDOFF_METRES];
        let tests = blocks(point);
        let clear = tests.clear();
        let direction = x.atan2(z).to_degrees().rem_euclid(360.0);
        checks.push(StandoffCheck {
            direction_degrees: direction,
            point_xz: point,
            clear,
            tests,
        });
        if clear {
            return Standoff {
                point_xz: Some(point),
                direction_degrees: Some(direction),
                line_point_clear: index == 0,
                static_checked: true,
                checks,
            };
        }
    }
    Standoff {
        point_xz: None,
        direction_degrees: None,
        line_point_clear: false,
        static_checked: true,
        checks,
    }
}

/// The templates of the monsters an attack may fight: every one, or the qualifying ones.
pub(super) type Qualifies<'a> = Box<dyn Fn(u32) -> bool + 'a>;

/// The monster the attack step fights next, with its distance and the templates it may fight: the nearest live one
/// (TST-042 step 3), or with `qualifying_only` (after a kill) or when none is within 40 m, the nearest of a
/// qualifying template, after moving to a clear standoff from its spawn area or spawning it when needed. A
/// `skipped` monster (one the client could not reach, Q-1990) is never chosen again.
pub(super) fn monster<'a>(
    live: &mut Live<'_>,
    server: &'a Embedded,
    qualifying_only: bool,
    skipped: &BTreeSet<EntityId>,
    checks: &mut DamageChecks,
    chosen: &mut Option<MonsterSpawn>,
    prepared: &mut Vec<CommandResult>,
) -> Result<(EntityId, f32, Qualifies<'a>)> {
    if !qualifying_only && let Some((target, distance)) = nearest_monster(&live.front, skipped, |_| true)? {
        return Ok((target, distance, Box::new(|_| true)));
    }
    let player = live
        .front
        .world_player()
        .ok_or("no world character for preparation")?;
    let [x, _, z] = player.position;
    let zone = player.zone;
    let level = live
        .front
        .hud
        .as_ref()
        .ok_or("no HUD state for preparation")?
        .items
        .player
        .level;
    let max_level = level.max(5);
    let content = server.content();
    let hosted = content
        .hosted_zones
        .get(&zone)
        .ok_or("player zone is not hosted")?;
    let failed_templates = checks
        .get_or_check(|| while_stepping(live, || failed_damage_checks(&server.check_content()?)))?
        .clone();
    let qualifies = move |id| {
        !failed_templates.contains(&id)
            && content
                .server_data
                .npc(id)
                .is_some_and(|npc| npc.template.kind == NpcKind::Monster && npc.template.level <= max_level)
    };
    if qualifying_only && let Some((target, distance)) = nearest_monster(&live.front, skipped, &qualifies)? {
        return Ok((target, distance, Box::new(qualifies)));
    }
    let spawn = (0..hosted.data.spawns.len())
        .filter_map(|index| content.server_data.spawn(zone, index))
        .filter(|row| qualifies(row.npc.template.id))
        .filter_map(|row| {
            let [cx, cz] = spawn_centre(row.spawn)?;
            Some(MonsterSpawn {
                zone,
                zone_file: hosted.asset_id.to_string(),
                spawn_index: row.index,
                template: row.npc.template.id,
                template_level: row.npc.template.level,
                centre_xz: [cx, cz],
                distance_metres: (cx - x).hypot(cz - z),
                standoff: None,
                spawn_reason: None,
            })
        })
        .min_by(|a, b| a.distance_metres.total_cmp(&b.distance_metres))
        .ok_or_else(|| {
            format!(
                "{}: no spawn of a monster at level {max_level} or lower passing TST-041 damageability",
                hosted.asset_id
            )
        })?;
    let template = spawn.template;
    // Q-1990, Q-1992: the point must be clear by the walk's own collision test, from the character's side around.
    let mover = RunMover::from_live(live)?;
    let checked = live.renderer.scene.with_movement_geometry(|world| {
        standoff(spawn.centre_xz, [x, z], |point| mover.stand_blocks(world, point))
    });
    let standoff = checked.unwrap_or_else(|| Standoff {
        static_checked: false,
        ..standoff(spawn.centre_xz, [x, z], |_| StandBlocks::default())
    });
    let point = standoff.point_xz;
    let chosen = chosen.insert(MonsterSpawn {
        standoff: Some(standoff),
        ..spawn
    });
    if let Some([x, z]) = point {
        let displayed_z = z * f32::from(HudSettings::from_profile(&live.front.content.profile).coords_z_sign);
        gm(
            live,
            server,
            GmLevel::GameMaster,
            format!("goto {zone} {x} {displayed_z}"),
            prepared,
        )?;
        let deadline = Instant::now() + SPAWN_WAIT;
        loop {
            if let Some((target, distance)) = nearest_monster(&live.front, skipped, &qualifies)? {
                return Ok((target, distance, Box::new(qualifies)));
            }
            if Instant::now() >= deadline {
                break;
            }
            paced_frame(live)?;
        }
        chosen.spawn_reason = Some("no qualifying monster within 40 m 20 s after the goto");
    } else {
        chosen.spawn_reason = Some("no clear standoff point around the spawn centre");
    }
    gm(
        live,
        server,
        GmLevel::GameMaster,
        format!("spawn {template}"),
        prepared,
    )?;
    live.until("a qualifying live monster within 40 m after spawn", |front| {
        nearest_monster(front, skipped, &qualifies).is_ok_and(|target| target.is_some())
    })?;
    let (target, distance) =
        nearest_monster(&live.front, skipped, &qualifies)?.ok_or("spawned monster unavailable")?;
    Ok((target, distance, Box::new(qualifies)))
}

/// The monster templates that failed TST-041's damage checks, found once per smoke run: the check opens and checks
/// the whole release again, which can take long on a full one.
#[derive(Default)]
pub(super) struct DamageChecks(Option<BTreeSet<u32>>);

impl DamageChecks {
    /// The cached templates, or those `check` finds; a failed check is not cached.
    fn get_or_check(&mut self, check: impl FnOnce() -> Result<BTreeSet<u32>>) -> Result<&BTreeSet<u32>> {
        let failed = match self.0.take() {
            Some(failed) => failed,
            None => check()?,
        };
        Ok(self.0.insert(failed))
    }
}

/// Runs `work` on its own thread while `live` steps paced frames, so the client keeps receiving and the world keeps
/// moving as it would for a player, rather than leaving the server's messages queued until `work` returns.
fn while_stepping<T: Send>(live: &mut Live<'_>, work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    step_while(work, || paced_frame(live))
}

/// Runs `work` on a scoped thread and calls `frame` until it finishes. A failed frame ends the wait with its error
/// once `work` has finished.
fn step_while<T: Send>(
    work: impl FnOnce() -> Result<T> + Send,
    mut frame: impl FnMut() -> Result<()>,
) -> Result<T> {
    std::thread::scope(|scope| {
        let worker = scope.spawn(work);
        while !worker.is_finished() {
            frame()?;
        }
        worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn spawn_centre(spawn: &Spawn) -> Option<[f32; 2]> {
    match spawn.area {
        Some(SpawnArea::Rect {
            rect: [x1, z1, x2, z2],
        }) => Some([x1.midpoint(x2), z1.midpoint(z2)]),
        Some(SpawnArea::Circle { circle: [x, z, _] }) => Some([x, z]),
        None => spawn.position.map(|[x, _, z]| [x, z]),
    }
}

fn failed_damage_checks(report: &ContentCheckReport) -> Result<BTreeSet<u32>> {
    // The server exposes TST-041 through release diagnostics. Use the reported IDs for both
    // errors and warnings, since this step needs a damageable target regardless of severity.
    const PREFIX: &str = "TST-041 damageability: ";
    let mut failed = BTreeSet::new();
    for problem in report.problems.iter().chain(&report.warnings) {
        let Some(details) = problem.message.strip_prefix(PREFIX) else {
            continue;
        };
        if let Some((ids, _)) = details
            .strip_prefix("monster template IDs ")
            .and_then(|group| group.split_once(" ("))
        {
            for id in ids.split(", ") {
                failed.insert(id.parse().map_err(|_| problem.to_string())?);
            }
        } else if let Some((id, _)) = details
            .strip_prefix("monster template ")
            .and_then(|detail| detail.split_once(','))
        {
            failed.insert(id.parse().map_err(|_| problem.to_string())?);
        } else {
            return Err(problem.to_string().into());
        }
    }
    Ok(failed)
}

pub(super) fn skill(
    live: &mut Live<'_>,
    server: &Embedded,
    id: u32,
    prepared: &mut Vec<CommandResult>,
) -> Result<bool> {
    let hud = live.front.hud.as_ref().ok_or("no skill window state")?;
    let player = &hud.items.player;
    let tables = &live.front.content.tables;
    let skill = tables
        .get("skills")
        .and_then(|table| table.get(id))
        .ok_or("speed skill row unavailable")?;
    let page = uint(skill, "page")
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(0);
    let required = uint(skill, "required")
        .and_then(|value| u16::try_from(value).ok())
        .unwrap_or(0);
    let skill_classes = classes(skill);
    let allows_skill = |class| skill_classes.is_empty() || skill_classes.contains(&class);
    let assigned = hud.skill_window.point_count(page);
    let needs_points = page != 0 && assigned < required;
    let points_page = tables
        .get("skill_pages")
        .and_then(|table| table.get(u32::from(page)));
    let page_classes = points_page.map(classes).unwrap_or_default();
    let class = if needs_points && !(allows_skill(player.class) && page_classes.contains(&player.class)) {
        page_classes.iter().copied().find(|&class| allows_skill(class))
    } else {
        None
    }
    .or_else(|| {
        skill_classes
            .first()
            .copied()
            .filter(|_| !allows_skill(player.class))
    });
    let min_level = if page == 0
        || (needs_points
            && points_page.is_some_and(|row| matches!(row.get("cap_level"), Some(Value::Bool(true)))))
    {
        required
    } else {
        0
    };
    let level = player.level;
    if let Some(class) = class {
        gm(
            live,
            server,
            GmLevel::Administrator,
            format!("class {class}"),
            prepared,
        )?;
    }
    if level < min_level {
        gm(
            live,
            server,
            GmLevel::GameMaster,
            format!("level {min_level}"),
            prepared,
        )?;
    }
    if needs_points {
        let needed = required - assigned;
        let free = live
            .front
            .hud
            .as_ref()
            .ok_or("no skill window state")?
            .skill_window
            .free_points();
        if free < needed {
            gm(
                live,
                server,
                GmLevel::GameMaster,
                format!("skillpoints {needed}"),
                prepared,
            )?;
        }
        for total in assigned + 1..=required {
            spend(live, page, total, prepared)?;
        }
    }
    Ok(needs_points)
}

fn classes(row: RowRef<'_>) -> Vec<u16> {
    let Some(Value::List(list)) = row.get("classes") else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|value| match value {
            Value::UInt(class) => u16::try_from(*class).ok(),
            _ => None,
        })
        .collect()
}

fn gm(
    live: &mut Live<'_>,
    server: &Embedded,
    privilege: GmLevel,
    command: String,
    prepared: &mut Vec<CommandResult>,
) -> Result<()> {
    let player = live
        .front
        .world_player()
        .ok_or("no world character for preparation")?;
    let (zone, character) = (player.zone, CharId(player.character.summary.id));
    if !server.set_character_gm_level(zone, character, privilege) {
        return record(
            prepared,
            command,
            Err("could not grant GM privileges to the smoke character".into()),
        );
    }
    let result = (|| -> Result<_> {
        live.front.send_world(ClientMessage::GmCommand {
            line: command.clone(),
        })?;
        live.link.borrow_mut().gm_result()
    })();
    let restored = server.set_character_gm_level(zone, character, GmLevel::Player);
    record(prepared, command, result)?;
    if !restored {
        return Err("could not restore the smoke character's player privileges".into());
    }
    live.step()
}

fn spend(live: &mut Live<'_>, page: u8, expected: u16, prepared: &mut Vec<CommandResult>) -> Result<()> {
    let command = format!("SkillPointSpend page {page} +1");
    let result = (|| -> Result<_> {
        // The skill window learns page-gated skills by spending one point per request.
        live.front
            .send_world(ClientMessage::SkillPointSpend { page, points: 1 })?;
        let mut reply = None;
        live.link.borrow_mut().wait_for_world(&command, |message| {
            if let ServerMessage::SkillPoints { reason, free, pages } = message
                && matches!(reason, SkillPointsReason::Spend | SkillPointsReason::Refused)
            {
                let total = pages
                    .iter()
                    .find(|entry| entry.page == page)
                    .map_or(0, |entry| entry.points);
                reply = Some((
                    *reason == SkillPointsReason::Spend && total == expected,
                    format!("SkillPoints {reason:?}, page {page}: {total}, free: {free}"),
                ));
            }
            Ok(reply.is_some())
        })?;
        reply.ok_or_else(|| "no SkillPoints reply".into())
    })();
    record(prepared, command, result)?;
    live.step()
}

fn record(prepared: &mut Vec<CommandResult>, command: String, result: Result<(bool, String)>) -> Result<()> {
    let (ok, reply) = result.unwrap_or_else(|error| (false, error.to_string()));
    let error = (!ok).then(|| format!("{command}: {reply}"));
    prepared.push(CommandResult { command, ok, reply });
    match error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// TST-042 (#106): the attack step's content check runs while the client steps frames, so the server's messages
    /// are received as they arrive rather than queued until the check returns.
    #[test]
    fn tst_042_frames_advance_while_the_content_check_runs() -> Result<()> {
        let frames = AtomicUsize::new(0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let seen = step_while(
            || {
                // The check finishes only once the client has stepped three frames meanwhile.
                while frames.load(Ordering::SeqCst) < 3 {
                    if Instant::now() >= deadline {
                        return Err("no frame stepped while the check ran".into());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(frames.load(Ordering::SeqCst))
            },
            || {
                frames.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(1));
                Ok(())
            },
        )?;
        assert!(seen >= 3, "{seen} frames");
        Ok(())
    }

    /// TST-042 (#106): a smoke run checks the release's content once; later attempts reuse the failed templates, and
    /// a failed check is tried again.
    #[test]
    fn tst_042_damage_checks_run_once_per_smoke_run() -> Result<()> {
        let mut checks = DamageChecks::default();
        let mut runs = 0;
        assert!(
            checks
                .get_or_check(|| {
                    runs += 1;
                    Err("synthetic check failure".into())
                })
                .is_err()
        );
        for _ in 0..2 {
            let failed = checks.get_or_check(|| {
                runs += 1;
                Ok(BTreeSet::from([7]))
            })?;
            assert_eq!(failed, &BTreeSet::from([7]));
        }
        assert_eq!(runs, 2, "the failed check and one successful check");
        Ok(())
    }

    fn blocked() -> StandBlocks {
        StandBlocks {
            placed_y: Some(0.0),
            outward: vec![super::super::heading::PathBlock {
                kind: super::super::heading::BlockKind::Static,
                entity: None,
                metres: 0.0,
            }],
            ..StandBlocks::default()
        }
    }

    fn near(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-3
    }

    /// Q-1990: when the point on the line is not clear, the 8 directions around the spawn centre start from the
    /// character's side and step 45° the way the client's headings increase (from +z towards +x); with none clear
    /// there is no point, and the session spawns the monster.
    #[test]
    fn q1990_tst_042_standoff_directions_start_from_the_characters_side() {
        // The character stands 30 m from the centre along −x: its side is heading 270°.
        let centre = [100.0, -40.0];
        let mut tried = Vec::new();
        let chosen = standoff(centre, [70.0, -40.0], |point| {
            tried.push(point);
            blocked()
        });
        assert_eq!(chosen.point_xz, None, "{chosen:?}");
        assert_eq!(chosen.direction_degrees, None);
        assert!(!chosen.line_point_clear);
        let directions: Vec<_> = chosen
            .checks
            .iter()
            .map(|check| check.direction_degrees.round() as i32 % 360)
            .collect();
        assert_eq!(directions, [270, 315, 0, 45, 90, 135, 180, 225]);
        let expected = [
            [90.0, -40.0],
            [92.929, -32.929],
            [100.0, -30.0],
            [107.071, -32.929],
            [110.0, -40.0],
            [107.071, -47.071],
            [100.0, -50.0],
            [92.929, -47.071],
        ];
        assert_eq!(tried.len(), 8);
        for ((point, check), want) in tried.iter().zip(&chosen.checks).zip(expected) {
            assert!(near(*point, want), "{point:?} != {want:?}");
            assert_eq!(check.point_xz, *point);
            assert_eq!(check.tests, blocked());
            assert!(!check.clear);
        }

        // The first clear direction wins, and nothing after it is checked.
        let mut count = 0;
        let chosen = standoff(centre, [70.0, -40.0], |_| {
            count += 1;
            if count < 4 {
                blocked()
            } else {
                StandBlocks::default()
            }
        });
        assert_eq!(chosen.checks.len(), 4);
        assert!(near(chosen.point_xz.unwrap(), [107.071, -32.929]), "{chosen:?}");
        assert_eq!(chosen.direction_degrees.map(f32::round), Some(45.0));
        assert!(!chosen.line_point_clear);
    }

    /// Q-1990: a clear point on the line from the character is the point the preparation always took, 10 m short of
    /// the centre, and only it is checked.
    #[test]
    fn q1990_tst_042_clear_line_point_is_unchanged() {
        let (centre, from): ([f32; 2], [f32; 2]) = ([40.0, 78.0], [3.5, 12.25]);
        let distance = (centre[0] - from[0]).hypot(centre[1] - from[1]);
        let fraction = (distance - SPAWN_STANDOFF_METRES) / distance;
        let line = [
            from[0] + (centre[0] - from[0]) * fraction,
            from[1] + (centre[1] - from[1]) * fraction,
        ];
        let chosen = standoff(centre, from, |_| StandBlocks::default());
        assert!(near(chosen.point_xz.unwrap(), line), "{chosen:?} != {line:?}");
        assert!(chosen.line_point_clear && chosen.static_checked);
        assert_eq!(chosen.checks.len(), 1);
    }
}
