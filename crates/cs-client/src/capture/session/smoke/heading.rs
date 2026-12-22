//! A clear heading for the measured walks and runs (TST-042 steps 2 and 4).
//!
//! The run holds `move_forward` along the player's heading. Anything that stops the run fails the speed check for a
//! reason unrelated to the skill, so the step first turns to the nearest candidate heading whose path is clear: of
//! living hostile characters within INP-090's blocking distance, and of the static world the local mover steps
//! against (zone collision, placed objects, ground it refuses and the zone's edge). The static check steps a copy of
//! the local mover along the path over the zone's own movement geometry, so it sees what the run will see (#77).
//! A measured run that still stops short is reported as such ([`StopWatch`]) rather than as a slow run.

use cs_engine::assets::Result;
use cs_profile::{Profile, ProfileValue};
use cs_world::{
    entities::EntityId,
    movement::{
        Form, Mode, MovementSettings, MovementWorld, Mover, Step, Vec2, Vec3, angle_delta, facing, xz,
    },
};
use serde::Serialize;

use super::{Live, RATE, paced_frame};

/// Extra path length checked beyond the run's expected distance.
const MARGIN_METRES: f32 = 3.0;
const STEP_DEGREES: i32 = 30;
/// Turning the player at the profile's smooth turn rate takes well under this.
const TURN_FRAMES: usize = (RATE * 3.0) as usize;
const REACHED_RADIANS: f32 = 0.001;
/// A simulated frame that covers less than this share of the full stride was blocked or slid along collision.
const FULL_STRIDE: f32 = 0.999;
/// How far past a blocked stride the probe looks when naming what blocked it.
const NAMING_REACH_METRES: f32 = 1.0;
/// How far the standing test (Q-1990) runs the mover from a point in each direction: a stride and the body's
/// clearance around it. The walk in (Q-1992) starts this far out.
const STAND_METRES: f32 = 1.0;
/// The cover test (Q-1992) runs straight down from this far above the placed feet …
const COVER_FROM_METRES: f32 = 100.0;
/// … to this far above them.
const COVER_TO_METRES: f32 = 2.0;
/// A displayed step shorter than this is no movement (as the step's speed frames count it).
const MOVING_METRES: f32 = 0.0001;
/// A candidate this close to the heading of a run that stopped short is that run's heading.
const SAME_HEADING_RADIANS: f32 = 0.01;

/// A character the run may meet, as the client's movement step sees it: displayed position (ENT-041) and body
/// height. `hostile` is the client's own judgement, the one INP-090 selects blockers by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Blocker {
    pub id: EntityId,
    pub position: Vec3,
    pub height: f32,
    pub alive: bool,
    /// Whether INP-090 lets this character block at all (`BlockKinds::blocks`), hostility included.
    pub hostile: bool,
}

/// INP-090's `move.block_factor` and `move.block_range`, with the same defaults as the movement settings.
#[derive(Debug, Clone, Copy)]
pub(super) struct BlockRule {
    pub factor: f32,
    pub range: f32,
}

impl BlockRule {
    pub fn from_profile(profile: &Profile) -> Self {
        let number = |key, default| profile.float(key).unwrap_or(default) as f32;
        Self {
            factor: number("move.block_factor", 0.4),
            range: number("move.block_range", 32.0),
        }
    }
}

/// INP-090's choice of which characters can block at all: a GM player never; other players by
/// `move.block_players` (default hostile); an NPC whose look is in `move.npc_never_collide` never,
/// one in `move.npc_always_collide` always, otherwise when hostile. The zone's other-nation rule only
/// removes blockers, so it is left out here and the check errs towards turning.
struct BlockKinds {
    players: Option<bool>,
    npc_always: Vec<u32>,
    npc_never: Vec<u32>,
}

impl BlockKinds {
    fn from_profile(profile: &Profile) -> Self {
        let ids = |key| -> Vec<u32> {
            profile
                .list(key)
                .unwrap_or_default()
                .iter()
                .filter_map(|value| match value {
                    ProfileValue::Int(id) => u32::try_from(*id).ok(),
                    _ => None,
                })
                .collect()
        };
        Self {
            players: match profile.str("move.block_players") {
                Some("all") => Some(true),
                Some("none") => Some(false),
                _ => None,
            },
            npc_always: ids("move.npc_always_collide"),
            npc_never: ids("move.npc_never_collide"),
        }
    }

    fn blocks(&self, player: bool, gm: bool, look: u32, hostile: bool) -> bool {
        if player {
            !gm && self.players.unwrap_or(hostile)
        } else {
            !self.npc_never.contains(&look) && (self.npc_always.contains(&look) || hostile)
        }
    }
}

/// What keeps a candidate's path from being clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum BlockKind {
    /// A living character INP-090 lets block the player.
    Character,
    /// Zone collision or a placed object: the mover's probe stopped the step, or the step slid along it.
    Static,
    /// Ground the mover refuses: a slope it may not climb, or a rise or drop beyond its step.
    Terrain,
    /// The zone's edge, or a point without terrain.
    ZoneEdge,
    /// An earlier measured run along this heading stopped short (a [`RunStop`]).
    RunStopped,
}

/// One thing blocking a candidate's path.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(super) struct PathBlock {
    pub kind: BlockKind,
    /// The blocking character.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<EntityId>,
    /// How far along the path it blocks: where the path comes within a character's reach, or what the simulated
    /// run covered before the step that stopped. A heading where a run stopped short reports 0: the player stands
    /// where it stopped.
    pub metres: f32,
}

/// A walk in to a point (Q-1992) that was blocked: the direction from the point to where the mover started, 1 m out
/// (a heading, 0° along +z), and what blocked it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(super) struct WalkInBlock {
    pub direction_degrees: f32,
    #[serde(flatten)]
    pub block: PathBlock,
}

/// Whether a character can stand at a point by the walk's own collision test (TST-042 step 3, Q-1990, Q-1992): the
/// placed height and each test's result. The point is clear when every test passes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(super) struct StandBlocks {
    /// The placed feet height; null when the point is outside the zone or without terrain (then only `outward`
    /// is filled, with the zone's edge).
    pub placed_y: Option<f32>,
    /// What blocked the runs outward from the point.
    pub outward: Vec<PathBlock>,
    /// What blocked the walks in to the point, each with its direction.
    pub walk_in: Vec<WalkInBlock>,
    /// Whether the test straight down meets a collision face, and the height of the first one it meets.
    pub covered: bool,
    pub cover_height: Option<f32>,
}

impl StandBlocks {
    pub fn clear(&self) -> bool {
        self.outward.is_empty() && self.walk_in.is_empty() && !self.covered
    }
}

/// A candidate heading the step tried, with what blocked it (nothing for the heading chosen).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct HeadingCheck {
    pub heading_degrees: f32,
    pub blocked_by: Vec<PathBlock>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Choice {
    /// The first candidate heading whose path is clear, or none.
    pub heading: Option<f32>,
    /// The characters that blocked the candidates tried before it (all of them when none is clear).
    pub blockers: Vec<EntityId>,
    /// Each candidate tried, in order, with what blocked it.
    pub checks: Vec<HeadingCheck>,
}

/// The current heading first, then 30° steps alternately to either side, ending opposite.
fn candidates(heading: f32) -> impl Iterator<Item = f32> {
    let steps = 180 / STEP_DEGREES;
    (0..=steps)
        .flat_map(move |step| {
            let degrees = step * STEP_DEGREES;
            let sides: &[i32] = if step == 0 || step == steps {
                &[1]
            } else {
                &[1, -1]
            };
            sides.iter().map(move |sign| sign * degrees)
        })
        .map(move |degrees| heading + (degrees as f32).to_radians())
}

/// The characters that would block a straight walk of `metres` from `origin` along `heading` under INP-090: a
/// living hostile character c blocks a step from P when |P − c| < factor × (h_player + h_c), |P − c| is within the
/// block range and the step ends nearer to c. Along a straight path the distance to c falls until the point
/// nearest c, so the path is blocked when that point (or the path's end, if sooner) is within reach.
fn path_blockers(
    origin: Vec3,
    heading: f32,
    metres: f32,
    body_height: f32,
    rule: BlockRule,
    blockers: &[Blocker],
) -> Vec<PathBlock> {
    let direction = facing(heading);
    blockers
        .iter()
        .filter(|blocker| blocker.alive && blocker.hostile)
        .filter_map(|blocker| {
            let towards = (blocker.position - origin).dot(direction);
            if towards <= 0.0 {
                return None;
            }
            let nearest = origin + direction * towards.min(metres);
            let range = nearest.distance(blocker.position);
            let reach = rule.factor * (body_height + blocker.height);
            (range <= rule.range && range < reach).then(|| {
                // The path enters the character's reach this far before the point nearest it.
                let side = blocker.position.distance(origin + direction * towards);
                let entry = towards - (reach * reach - side * side).max(0.0).sqrt();
                PathBlock {
                    kind: BlockKind::Character,
                    entity: Some(blocker.id),
                    metres: entry.clamp(0.0, metres),
                }
            })
        })
        .collect()
}

/// The nearest candidate heading (the current one first) whose path of `metres` neither a character nor `ground`
/// blocks; `ground` names the first static block along a candidate's path.
pub(super) fn choose(
    origin: Vec3,
    heading: f32,
    metres: f32,
    body_height: f32,
    rule: BlockRule,
    blockers: &[Blocker],
    mut ground: impl FnMut(f32) -> Option<PathBlock>,
) -> Choice {
    let mut characters = Vec::new();
    let mut checks = Vec::new();
    let mut chosen = None;
    for candidate in candidates(heading) {
        let mut blocked_by = path_blockers(origin, candidate, metres, body_height, rule, blockers);
        blocked_by.extend(ground(candidate));
        characters.extend(blocked_by.iter().filter_map(|block| block.entity));
        let clear = blocked_by.is_empty();
        checks.push(HeadingCheck {
            heading_degrees: degrees(candidate),
            blocked_by,
        });
        if clear {
            chosen = Some(candidate);
            break;
        }
    }
    characters.sort_unstable();
    characters.dedup();
    Choice {
        heading: chosen,
        blockers: characters,
        checks,
    }
}

/// The local player's movement step as its frame step runs it (INP-070 onward): the movement settings, the step's
/// zone, GM state, speed factor and body, and the player's form.
#[derive(Debug, Clone)]
pub(super) struct RunMover {
    pub settings: MovementSettings,
    pub step: Step,
    pub form: Form,
}

impl RunMover {
    /// The local player's movement step as the frame step builds it (`WorldControls::step`), for a held
    /// `move_forward` without GM turbo.
    pub fn from_live(live: &Live<'_>) -> Result<Self> {
        let profile = &live.front.content.profile;
        let controls = live.front.world_controls().ok_or("world controls unavailable")?;
        let gm = i64::from(live.front.input.world.gm_level) >= profile.int("controls.gm_level").unwrap_or(1);
        Ok(Self {
            settings: MovementSettings::from_profile(profile),
            step: Step {
                dt: (1.0 / RATE) as f32,
                travel_limit: None,
                zone: controls.zone(),
                gm,
                speed_factor: controls.speed_factor(),
                gm_turbo: false,
                free_move_factor: 0.0,
                body: controls.body,
            },
            form: controls.mover.form.clone(),
        })
    }

    /// What keeps a character from standing at `point` by the walk's own collision test (TST-042 step 3, Q-1990,
    /// Q-1992). A point outside the zone or without terrain is the zone's edge. Otherwise a copy of the mover is
    /// placed there as a `goto` places the character (on the terrain, or a surface the placement takes), and with
    /// the mover's own step as a player without GM privileges:
    /// - `outward`: it runs [`STAND_METRES`] in each of 8 directions (45° apart, as the mover's own radial probes);
    /// - `walk_in`: a copy placed the same way [`STAND_METRES`] out in each of those directions runs back to the
    ///   point (a start outside the zone or without terrain is the zone's edge);
    /// - `covered`: a front-face test straight down, from [`COVER_FROM_METRES`] above the placed feet to
    ///   [`COVER_TO_METRES`] above them, meets a collision face (so a point under a roof, an arch or a bridge is
    ///   covered).
    ///
    /// The runs' blocks are the collisions ([`BlockKind::Static`]) and zone edges they meet; ground the mover refuses
    /// (a slope) does not keep a character from standing there. The walk tests front faces only, so a run out of a
    /// closed building passes; the walk in meets its walls and the cover test its roof.
    pub fn stand_blocks(&self, world: &impl MovementWorld, [x, z]: [f32; 2]) -> StandBlocks {
        let edge = PathBlock {
            kind: BlockKind::ZoneEdge,
            entity: None,
            metres: 0.0,
        };
        let player = Self {
            step: Step {
                gm: false,
                ..self.step
            },
            ..self.clone()
        };
        let point = Vec2::new(x, z);
        let Some(placed) = player.placed(world, point) else {
            return StandBlocks {
                outward: vec![edge],
                ..StandBlocks::default()
            };
        };
        let headings = || (0..8).map(|index| index as f32 * std::f32::consts::FRAC_PI_4);
        let run = |origin, heading| {
            player
                .first_block(world, origin, heading, STAND_METRES)
                .filter(|block| matches!(block.kind, BlockKind::Static | BlockKind::ZoneEdge))
        };
        let outward = headings().filter_map(|heading| run(placed, heading)).collect();
        let walk_in = headings()
            .filter_map(|heading| {
                let block = match player.placed(world, xz(placed + facing(heading) * STAND_METRES)) {
                    Some(start) => run(start, heading + std::f32::consts::PI)?,
                    None => edge,
                };
                Some(WalkInBlock {
                    direction_degrees: degrees(heading),
                    block,
                })
            })
            .collect();
        let cover_height = world.cover(point, placed.y + COVER_TO_METRES, placed.y + COVER_FROM_METRES);
        StandBlocks {
            placed_y: Some(placed.y),
            outward,
            walk_in,
            covered: cover_height.is_some(),
            cover_height,
        }
    }

    /// Where a `goto` to `point` places the character: on the terrain, or a surface the mover's placement takes.
    /// None outside the zone or without terrain.
    fn placed(&self, world: &impl MovementWorld, point: Vec2) -> Option<Vec3> {
        let terrain = world.terrain_height(point).filter(|_| world.inside(point))?;
        let mut placed = Mover::new(Vec3::new(point.x, terrain, point.y), 0.0, &self.settings);
        placed.place(placed.position, 0.0, false);
        placed.ground_placement(world, &self.settings, self.step.zone, true);
        Some(placed.position)
    }

    /// The first static block on a straight run of `metres` from `origin` along `heading`: a copy of the local
    /// mover runs the path over `world` frame by frame with the mover's own step (its forward and radial probes,
    /// the slide along collision, step-up and step-down, the slope rule and the zone's edge), and the path is
    /// blocked where a frame does not cover the full stride along the heading.
    pub fn first_block(
        &self,
        world: &impl MovementWorld,
        origin: Vec3,
        heading: f32,
        metres: f32,
    ) -> Option<PathBlock> {
        let mut mover = Mover::new(origin, heading, &self.settings);
        mover.form = self.form.clone();
        mover.running = true;
        mover.mode = Mode::Run;
        let stride = mover.speed(&self.settings, self.step).abs() * self.step.dt;
        if !stride.is_finite() || stride <= 0.0 {
            return None;
        }
        let direction = facing(heading);
        let mut travelled = 0.0;
        while travelled < metres {
            let before = mover.position;
            let outcome = mover.advance(world, &self.settings, self.step);
            let moved = xz(mover.position - before).dot(xz(direction));
            if outcome.blocked || mover.mode == Mode::Stopped || moved < stride * FULL_STRIDE {
                return Some(PathBlock {
                    kind: block_kind(world, before, direction, stride, outcome.blocked),
                    entity: None,
                    metres: travelled,
                });
            }
            travelled += moved;
        }
        None
    }
}

/// Names what stopped a simulated stride from `from`: the blocking itself is the mover's, this only labels it. A
/// stride that moved short without being blocked slid along collision.
fn block_kind(
    world: &impl MovementWorld,
    from: Vec3,
    direction: Vec3,
    stride: f32,
    blocked: bool,
) -> BlockKind {
    if !blocked {
        return BlockKind::Static;
    }
    let next = xz(from + direction * stride);
    let Some(terrain) = world.terrain_height(next).filter(|_| world.inside(next)) else {
        return BlockKind::ZoneEdge;
    };
    let reach = stride + NAMING_REACH_METRES;
    let probed = world
        .probe(from, direction, reach, None)
        .is_some_and(|hit| hit.t < f64::from(reach));
    let raised = world
        .surface(next, from.y + reach)
        .is_some_and(|hit| hit.point.y > terrain);
    if probed || raised {
        BlockKind::Static
    } else {
        BlockKind::Terrain
    }
}

/// What the step reports about the heading it ran along.
#[derive(Debug, Serialize)]
pub(super) struct RunHeading {
    /// The clear heading chosen, in degrees, or null when every candidate was blocked.
    clear_heading: Option<f32>,
    run_heading_degrees: f32,
    /// The player's position when the heading was chosen, where every candidate's path starts.
    run_from: [f32; 3],
    turned_degrees: f32,
    /// Whether the player reached the chosen heading before the run.
    heading_reached: bool,
    checked_metres: f32,
    /// The characters that blocked the candidates tried.
    heading_blockers: Vec<EntityId>,
    /// Whether the static world was checked too (false only when no zone was entered).
    static_checked: bool,
    /// Each candidate tried, in order, and what blocked it.
    heading_checks: Vec<HeadingCheck>,
}

/// Turns the player to a heading whose next `expected_metres` (plus a margin) are clear of blocking characters and
/// of the static world, avoiding the headings of `stopped` runs. With no clear heading the player keeps its heading
/// and the report names the blockers.
pub(super) fn face_clear_heading(
    live: &mut Live<'_>,
    expected_metres: f32,
    stopped: &[RunStop],
) -> Result<RunHeading> {
    let profile = &live.front.content.profile;
    let rule = BlockRule::from_profile(profile);
    let kinds = BlockKinds::from_profile(profile);
    let controls = live.front.world_controls().ok_or("world controls unavailable")?;
    let (origin, initial, body_height) = (
        controls.mover.position,
        controls.mover.heading,
        controls.body.height,
    );
    let mover = RunMover::from_live(live)?;
    let entities = live
        .front
        .world_entities
        .as_ref()
        .ok_or("world entities unavailable")?;
    let hostility = entities.hostility(&live.front.content);
    let store = &entities.store;
    let blockers: Vec<_> = store
        .remote()
        .filter_map(|entity| {
            let contact = entity.contact()?;
            Some(Blocker {
                id: entity.id,
                position: contact.position,
                height: contact.height,
                alive: contact.alive,
                hostile: kinds.blocks(
                    contact.player,
                    contact.gm,
                    contact.look,
                    hostility.hostile(store, entity, &entities.targeting.party),
                ),
            })
        })
        .collect();
    let metres = expected_metres + MARGIN_METRES;
    let checked = live.renderer.scene.with_movement_geometry(|world| {
        choose(origin, initial, metres, body_height, rule, &blockers, |heading| {
            stopped_along(stopped, heading).or_else(|| mover.first_block(world, origin, heading, metres))
        })
    });
    let static_checked = checked.is_some();
    let choice = checked.unwrap_or_else(|| {
        choose(origin, initial, metres, body_height, rule, &blockers, |heading| {
            stopped_along(stopped, heading)
        })
    });
    let target = choice.heading.unwrap_or(initial);
    if let Some(heading) = choice.heading
        && angle_delta(heading, initial).abs() >= REACHED_RADIANS
    {
        live.front
            .world_controls
            .as_mut()
            .ok_or("world controls unavailable")?
            .face(origin + facing(heading));
        for _ in 0..TURN_FRAMES {
            if reached(live, heading)? {
                break;
            }
            paced_frame(live)?;
        }
    }
    let heading_reached = reached(live, target)?;
    Ok(RunHeading {
        clear_heading: choice.heading.map(degrees),
        run_heading_degrees: degrees(target),
        run_from: origin.to_array(),
        turned_degrees: angle_delta(target, initial).to_degrees(),
        heading_reached,
        checked_metres: metres,
        heading_blockers: choice.blockers,
        static_checked,
        heading_checks: choice.checks,
    })
}

/// A candidate along the heading of a run that stopped short is blocked there, whatever the checks found.
fn stopped_along(stopped: &[RunStop], heading: f32) -> Option<PathBlock> {
    stopped
        .iter()
        .any(|stop| angle_delta(heading, stop.heading).abs() < SAME_HEADING_RADIANS)
        .then_some(PathBlock {
            kind: BlockKind::RunStopped,
            entity: None,
            metres: 0.0,
        })
}

/// Where a measured run stopped short, reported as the step's `blocked_at`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(super) struct RunStop {
    /// The run's frame (from 0) in which the player first did not move.
    pub frame: usize,
    /// The player's displayed position there.
    pub position: [f32; 3],
    pub heading_degrees: f32,
    /// The distance the run covered before it stopped.
    pub metres: f32,
    #[serde(skip)]
    heading: f32,
}

/// Watches a measured run's frames for a stop: a frame, after the run's first, in which the player does not move
/// although nothing holds its movement (no cast, root or other movement lock) and the server sent no correction.
#[derive(Debug, Default)]
pub(super) struct StopWatch {
    frames: usize,
    metres: f32,
    stop: Option<RunStop>,
}

impl StopWatch {
    /// Takes one frame of the run: the displayed distance it covered, whether movement was held, the server's
    /// corrections in it, and the player's displayed position and heading after it.
    pub fn frame(&mut self, metres: f32, held: bool, corrections: usize, position: Vec3, heading: f32) {
        let frame = self.frames;
        self.frames += 1;
        if self.stop.is_some() {
            return;
        }
        if metres > MOVING_METRES || held || corrections > 0 {
            self.metres += metres;
            return;
        }
        if frame > 0 || self.metres > 0.0 {
            self.stop = Some(RunStop {
                frame,
                position: position.to_array(),
                heading_degrees: degrees(heading),
                metres: self.metres,
                heading,
            });
        }
    }

    pub fn stop(&self) -> Option<RunStop> {
        self.stop
    }
}

fn reached(live: &Live<'_>, heading: f32) -> Result<bool> {
    let mover = &live
        .front
        .world_controls()
        .ok_or("world controls unavailable")?
        .mover;
    Ok(angle_delta(heading, mover.heading).abs() < REACHED_RADIANS)
}

fn degrees(heading: f32) -> f32 {
    heading.to_degrees().rem_euclid(360.0)
}

#[cfg(test)]
mod tests {
    use cs_profile::engine::{engine_tables, profile_schema};
    use cs_world::{
        collision::{FaceTest, Hit, segment_hit},
        movement::Body,
    };

    use super::{super::prepare::Standoff, *};

    const RULE: BlockRule = BlockRule {
        factor: 0.4,
        range: 32.0,
    };
    const BODY: f32 = 1.8;

    fn hostile(id: EntityId, position: Vec3) -> Blocker {
        Blocker {
            id,
            position,
            height: 1.0,
            alive: true,
            hostile: true,
        }
    }

    /// A point `metres` from the origin along `degrees` (heading 0 is +z, as `facing`).
    fn at(degrees: f32, metres: f32) -> Vec3 {
        facing(degrees.to_radians()) * metres
    }

    fn open(_: f32) -> Option<PathBlock> {
        None
    }

    #[test]
    fn tst_042_run_heading_keeps_a_clear_current_heading() {
        let blockers = [
            // Ahead and within reach, but dead or not hostile.
            Blocker {
                alive: false,
                ..hostile(1, at(0.0, 2.5))
            },
            Blocker {
                hostile: false,
                ..hostile(2, at(0.0, 3.0))
            },
            // Within reach but behind: each step moves away from it.
            hostile(3, at(180.0, 0.8)),
            // Ahead but beyond the checked distance.
            hostile(4, at(0.0, 13.0)),
            // Beside the path, outside its reach of 0.4 × (1.8 + 1.0) = 1.12 m.
            hostile(5, Vec3::new(1.2, 0.0, 5.0)),
        ];
        let choice = choose(Vec3::ZERO, 0.0, 10.0, BODY, RULE, &blockers, open);
        assert_eq!(choice.heading, Some(0.0));
        assert_eq!(choice.blockers, Vec::<EntityId>::new());
        assert_eq!(
            choice.checks,
            vec![HeadingCheck {
                heading_degrees: 0.0,
                blocked_by: Vec::new()
            }]
        );
    }

    #[test]
    fn tst_042_run_heading_turns_to_the_nearest_clear_candidate() {
        // A hostile character 2.5 m ahead blocks the current heading; 30° to one side passes it at 1.25 m.
        let ahead = hostile(7, at(0.0, 2.5));
        let choice = choose(Vec3::ZERO, 0.0, 10.0, BODY, RULE, &[ahead], open);
        assert_eq!(choice.blockers, vec![7]);
        let heading = choice.heading.unwrap();
        assert!((heading - 30f32.to_radians()).abs() < 1e-5, "{heading}");
        // It blocks from where the path comes within its reach of 1.12 m: 2.5 − 1.12 m along.
        let [first, _] = choice.checks.as_slice() else {
            panic!("{:?}", choice.checks)
        };
        let [block] = first.blocked_by.as_slice() else {
            panic!("{first:?}")
        };
        assert_eq!((block.kind, block.entity), (BlockKind::Character, Some(7)));
        assert!((block.metres - (2.5 - 1.12)).abs() < 1e-4, "{block:?}");

        // With that side blocked too, the other side at 30° is next.
        let side = hostile(8, at(30.0, 2.5));
        let choice = choose(Vec3::ZERO, 0.0, 10.0, BODY, RULE, &[ahead, side], open);
        assert_eq!(choice.blockers, vec![7, 8]);
        let heading = choice.heading.unwrap();
        assert!((heading + 30f32.to_radians()).abs() < 1e-5, "{heading}");

        // The candidates are relative to the current heading.
        let start = 90f32.to_radians();
        let ahead = hostile(9, Vec3::new(5.0, 0.0, 1.0) + at(90.0, 2.5));
        let choice = choose(Vec3::new(5.0, 0.0, 1.0), start, 10.0, BODY, RULE, &[ahead], open);
        let heading = choice.heading.unwrap();
        assert!((heading - 120f32.to_radians()).abs() < 1e-5, "{heading}");
    }

    #[test]
    fn tst_042_run_heading_reports_none_when_every_candidate_is_blocked() {
        let blockers: Vec<_> = (0..12)
            .map(|step| hostile(20 + step, at(step as f32 * 30.0, 2.0)))
            .collect();
        let choice = choose(Vec3::ZERO, 0.0, 10.0, BODY, RULE, &blockers, open);
        assert_eq!(choice.heading, None);
        assert_eq!(choice.blockers, (20..32).collect::<Vec<_>>());
        assert_eq!(choice.checks.len(), 12);
    }

    #[test]
    fn tst_042_run_heading_block_kinds_follow_the_collision_lists() {
        let kinds = BlockKinds {
            players: Some(false),
            npc_always: vec![9],
            npc_never: vec![7],
        };
        assert!(
            !kinds.blocks(false, false, 7, true),
            "a never-collide look never blocks"
        );
        assert!(
            kinds.blocks(false, false, 9, false),
            "an always-collide look blocks when friendly"
        );
        assert!(kinds.blocks(false, false, 3, true), "another hostile NPC blocks");
        assert!(
            !kinds.blocks(false, false, 3, false),
            "another friendly NPC does not"
        );
        assert!(!kinds.blocks(true, false, 0, true), "block_players = none");
        let default = BlockKinds {
            players: None,
            npc_always: vec![],
            npc_never: vec![],
        };
        assert!(
            default.blocks(true, false, 0, true),
            "a hostile player blocks by default"
        );
        assert!(!default.blocks(true, true, 0, true), "a GM player never blocks");
    }

    /// Flat ground at height 0 with optional collision faces (walls, roofs), a line beyond which the ground refuses
    /// an uphill step, and a zone edge, all across +z. Its probes and cover test meet front faces only, as the zone's
    /// own geometry.
    struct Field {
        walls: Vec<[Vec3; 3]>,
        refuses_from_z: Option<f32>,
        edge_z: Option<f32>,
    }

    impl Field {
        fn open() -> Self {
            Self {
                walls: Vec::new(),
                refuses_from_z: None,
                edge_z: None,
            }
        }

        /// Adds a solid block, 4 m high, over the square of half-width `half` around `[x, z]`: its four walls.
        fn solid(mut self, [x, z]: [f32; 2], half: f32) -> Self {
            let corner = |dx: f32, dz: f32, y: f32| Vec3::new(x + dx * half, y, z + dz * half);
            for [(ax, az), (bx, bz)] in [
                [(-1.0, -1.0), (1.0, -1.0)],
                [(1.0, -1.0), (1.0, 1.0)],
                [(1.0, 1.0), (-1.0, 1.0)],
                [(-1.0, 1.0), (-1.0, -1.0)],
            ] {
                let (a, b) = (corner(ax, az, -1.0), corner(bx, bz, -1.0));
                let (c, d) = (corner(ax, az, 4.0), corner(bx, bz, 4.0));
                self.walls.extend([[a, c, b], [b, c, d]]);
            }
            self
        }

        /// Adds a horizontal square of half-width `half` around `[x, z]` at height `y`, facing up: a roof on a
        /// [`Field::solid`] block of the same size at 4 m, or the top of a slab.
        fn roof(mut self, [x, z]: [f32; 2], half: f32, y: f32) -> Self {
            let corner = |dx: f32, dz: f32| Vec3::new(x + dx * half, y, z + dz * half);
            self.walls.extend([
                [corner(-1.0, -1.0), corner(-1.0, 1.0), corner(1.0, -1.0)],
                [corner(1.0, 1.0), corner(1.0, -1.0), corner(-1.0, 1.0)],
            ]);
            self
        }

        /// Adds a slab 0.3 m thick, open at its sides, with its top at `y`: an arch or a bridge over the point.
        fn slab(self, [x, z]: [f32; 2], half: f32, y: f32) -> Self {
            let mut field = self.roof([x, z], half, y);
            let corner = |dx: f32, dz: f32| Vec3::new(x + dx * half, y - 0.3, z + dz * half);
            field.walls.extend([
                [corner(-1.0, -1.0), corner(1.0, -1.0), corner(-1.0, 1.0)],
                [corner(1.0, 1.0), corner(-1.0, 1.0), corner(1.0, -1.0)],
            ]);
            field
        }

        /// A wall across the whole field at `z`, facing −z, 4 m high.
        fn wall(z: f32) -> Self {
            let (a, b) = (Vec3::new(-100.0, -1.0, z), Vec3::new(100.0, -1.0, z));
            let (c, d) = (Vec3::new(-100.0, 4.0, z), Vec3::new(100.0, 4.0, z));
            Self {
                walls: vec![[a, c, b], [b, c, d]],
                ..Self::open()
            }
        }
    }

    impl MovementWorld for Field {
        fn inside(&self, point: Vec2) -> bool {
            self.edge_z.is_none_or(|edge| point.y < edge)
        }

        fn terrain_height(&self, point: Vec2) -> Option<f32> {
            self.inside(point).then_some(0.0)
        }

        fn terrain_allows(&self, _: Vec2, to: Vec2) -> bool {
            self.refuses_from_z.is_none_or(|z| to.y < z)
        }

        fn surface(&self, _: Vec2, _: f32) -> Option<Hit> {
            None
        }

        fn probe(&self, from: Vec3, direction: Vec3, metres: f32, height: Option<f32>) -> Option<Hit> {
            let from = from + Vec3::Y * height.unwrap_or(0.6);
            self.walls
                .iter()
                .filter_map(|wall| segment_hit(from, from + direction * metres, *wall, FaceTest::Front, 0.0))
                .min_by(|a, b| a.t.total_cmp(&b.t))
        }

        fn cover(&self, point: Vec2, lower: f32, upper: f32) -> Option<f32> {
            let (top, bottom) = (
                Vec3::new(point.x, upper, point.y),
                Vec3::new(point.x, lower, point.y),
            );
            self.walls
                .iter()
                .filter_map(|face| segment_hit(top, bottom, *face, FaceTest::Front, 0.0))
                .map(|hit| hit.point.y)
                .filter(|&y| y > lower && y < upper)
                .reduce(f32::max)
        }
    }

    /// The default profile's movement, run at 30 frames a second with the speed factor of the synthetic buff.
    fn run_mover() -> RunMover {
        let profile = cs_profile::Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
        RunMover {
            settings: MovementSettings::from_profile(&profile),
            step: Step {
                dt: 1.0 / 30.0,
                travel_limit: None,
                zone: 1,
                gm: false,
                speed_factor: 1.5,
                gm_turbo: false,
                free_move_factor: 0.0,
                body: Body {
                    height: BODY,
                    radius: 0.5,
                    nation: 1,
                    turns: true,
                },
            },
            form: Form::default(),
        }
    }

    /// #77: a path into a wall, into ground the mover refuses or past the zone's edge is blocked where the mover
    /// stops, with no character anywhere near; a path that stays clear of them is clear.
    #[test]
    fn tst_042_run_heading_static_world_blocks_where_the_mover_stops() {
        let mover = run_mover();
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let cases = [
            (Field::wall(6.0), BlockKind::Static),
            (
                Field {
                    refuses_from_z: Some(6.0),
                    ..Field::open()
                },
                BlockKind::Terrain,
            ),
            (
                Field {
                    edge_z: Some(6.0),
                    ..Field::open()
                },
                BlockKind::ZoneEdge,
            ),
        ];
        for (field, kind) in cases {
            let block = mover
                .first_block(&field, origin, 0.0, 12.0)
                .unwrap_or_else(|| panic!("{kind:?} not found"));
            assert_eq!((block.kind, block.entity), (kind, None), "{block:?}");
            assert!((4.0..6.0).contains(&block.metres), "{block:?}");
            // Running along the wall (or the line) stays clear.
            assert_eq!(
                mover.first_block(&field, origin, 90f32.to_radians(), 12.0),
                None,
                "{kind:?}"
            );
            // A wall beyond the checked distance does not block.
            assert_eq!(mover.first_block(&field, origin, 0.0, 3.0), None, "{kind:?}");
        }
        assert_eq!(mover.first_block(&Field::open(), origin, 0.0, 12.0), None);
    }

    /// #77: with a wall across the current heading within the checked distance and no character around, the step
    /// turns to the nearest heading whose path the mover covers in full, and reports the wall on the headings it
    /// tried before.
    #[test]
    fn tst_042_run_heading_turns_away_from_a_wall_without_characters() {
        let mover = run_mover();
        let field = Field::wall(5.0);
        let origin = Vec3::ZERO;
        let metres = 12.0;
        let choice = choose(origin, 0.0, metres, BODY, RULE, &[], |heading| {
            mover.first_block(&field, origin, heading, metres)
        });
        // 0°, ±30° and ±60° reach the wall within 12 m (at 5, 5.77 and 10 m); 90° runs along it.
        let heading = choice.heading.unwrap();
        assert!((heading - 90f32.to_radians()).abs() < 1e-5, "{choice:?}");
        assert!(choice.blockers.is_empty(), "{choice:?}");
        let tried: Vec<_> = choice
            .checks
            .iter()
            .map(|check| (check.heading_degrees.round() as i32, check.blocked_by.len()))
            .collect();
        assert_eq!(
            tried,
            [(0, 1), (30, 1), (330, 1), (60, 1), (300, 1), (90, 0)],
            "{choice:?}"
        );
        assert!(
            choice.checks[..5]
                .iter()
                .all(|check| check.blocked_by[0].kind == BlockKind::Static),
            "{choice:?}"
        );
    }

    /// #77: a measured run that stops while nothing holds it is reported where it stopped; frames held by a lock or
    /// moved by a correction are not stops.
    #[test]
    fn tst_042_run_stop_is_the_first_unheld_frame_without_movement() {
        let mut watch = StopWatch::default();
        let mut position = Vec3::ZERO;
        for _ in 0..27 {
            position.z += 0.186;
            watch.frame(0.186, false, 0, position, 0.25);
        }
        watch.frame(0.0, true, 0, position, 0.25);
        watch.frame(0.0, false, 1, position, 0.25);
        assert_eq!(watch.stop(), None);
        for _ in 0..30 {
            watch.frame(0.0, false, 0, position, 0.25);
        }
        let stop = watch.stop().unwrap();
        assert_eq!(stop.frame, 29);
        assert_eq!(stop.position, position.to_array());
        assert!((stop.metres - 27.0 * 0.186).abs() < 1e-4, "{stop:?}");
        assert!(
            (stop.heading_degrees - 0.25f32.to_degrees()).abs() < 1e-4,
            "{stop:?}"
        );

        // A run that never starts stops at its second frame; its first may still be the press.
        let mut watch = StopWatch::default();
        watch.frame(0.0, false, 0, Vec3::ZERO, 0.0);
        assert_eq!(watch.stop(), None);
        watch.frame(0.0, false, 0, Vec3::ZERO, 0.0);
        assert_eq!(watch.stop().map(|stop| stop.frame), Some(1));
    }

    /// The standoff for a character at (0, 50) and a spawn centre at the origin: the point on the line is (0, 10).
    fn stand(mover: &RunMover, field: &Field) -> Standoff {
        super::super::prepare::standoff([0.0, 0.0], [0.0, 50.0], |point| mover.stand_blocks(field, point))
    }

    /// Each point checked: its direction (whole degrees) and whether it was clear.
    fn directions(chosen: &Standoff) -> Vec<(i32, bool)> {
        chosen
            .checks
            .iter()
            .map(|check| (check.direction_degrees.round() as i32 % 360, check.clear))
            .collect()
    }

    fn near(point: Option<[f32; 2]>, [x, z]: [f32; 2]) -> bool {
        point.is_some_and(|[px, pz]| (px - x).hypot(pz - z) < 1e-3)
    }

    /// The blocked walks in: each one's direction (whole degrees) and kind.
    fn walks_in(tests: &StandBlocks) -> Vec<(i32, BlockKind)> {
        tests
            .walk_in
            .iter()
            .map(|walk| (walk.direction_degrees.round() as i32 % 360, walk.block.kind))
            .collect()
    }

    /// Q-1990 (TST-042 step 3): in a synthetic zone whose point 10 m short of the spawn centre, on the line from the
    /// character, lies inside a solid block, the standoff is the first direction around the centre, from the
    /// character's side, where the mover's own step lets a character stand; with every direction inside a block there
    /// is none (the session spawns the monster). An open point on the line is kept.
    #[test]
    fn q1990_tst_042_standoff_avoids_points_inside_solid_scenery() {
        let mover = run_mover();
        let stand = |field: &Field| stand(&mover, field);

        // The open field keeps the point on the line, 10 m from the centre towards the character.
        let chosen = stand(&Field::open());
        assert!(near(chosen.point_xz, [0.0, 10.0]), "{chosen:?}");
        assert!(chosen.line_point_clear, "{chosen:?}");
        assert_eq!(directions(&chosen), [(0, true)]);

        // A block around the line point, and another around the next direction (45°, towards +x): the third, 90°.
        let diagonal = std::f32::consts::FRAC_1_SQRT_2 * 10.0;
        let field = Field::open()
            .solid([0.0, 10.0], 0.6)
            .solid([diagonal, diagonal], 0.6);
        let chosen = stand(&field);
        assert!(near(chosen.point_xz, [10.0, 0.0]), "{chosen:?}");
        assert!(!chosen.line_point_clear, "{chosen:?}");
        assert_eq!(chosen.direction_degrees.map(f32::round), Some(90.0));
        assert_eq!(directions(&chosen), [(0, false), (45, false), (90, true)]);
        assert!(
            chosen.checks[..2].iter().all(|check| {
                let blocks: Vec<_> = (check.tests.outward.iter())
                    .chain(check.tests.walk_in.iter().map(|walk| &walk.block))
                    .collect();
                !blocks.is_empty() && blocks.iter().all(|block| block.kind == BlockKind::Static)
            }),
            "{chosen:?}"
        );

        // Every direction inside a block: no point.
        let field = (0..8).fold(Field::open(), |field, index| {
            let heading = (index as f32 * 45.0).to_radians();
            field.solid([heading.sin() * 10.0, heading.cos() * 10.0], 0.6)
        });
        let chosen = stand(&field);
        assert_eq!(chosen.point_xz, None, "{chosen:?}");
        assert_eq!(chosen.checks.len(), 8);
        assert!(chosen.checks.iter().all(|check| !check.clear));

        // A point past the zone's edge is not clear either.
        let edge = Field {
            edge_z: Some(5.0),
            ..Field::open()
        };
        assert_eq!(
            mover.stand_blocks(&edge, [0.0, 10.0]),
            StandBlocks {
                outward: vec![PathBlock {
                    kind: BlockKind::ZoneEdge,
                    entity: None,
                    metres: 0.0
                }],
                ..StandBlocks::default()
            }
        );
    }

    /// Q-1992 (TST-042 step 3): a point inside a closed box whose faces all look outward, 0.8 m from one wall and
    /// more than 1 m from the others, passes the outward runs (the walk tests front faces only), but the walk in from
    /// 1 m out across that wall meets it, so the point is not clear and the next direction, outside the box, is.
    #[test]
    fn q1992_tst_042_walk_in_refuses_a_point_inside_a_closed_box() {
        let mover = run_mover();
        // x −3 … 3, z 4.8 … 10.8: the point (0, 10) is 0.8 m from the wall at z 10.8, 3 m and more from the others.
        let field = Field::open().solid([0.0, 7.8], 3.0);
        let tests = mover.stand_blocks(&field, [0.0, 10.0]);
        assert_eq!(tests.placed_y, Some(0.0), "{tests:?}");
        assert_eq!(
            tests.outward,
            [],
            "the outward runs alone call it clear: {tests:?}"
        );
        assert_eq!(walks_in(&tests), [(0, BlockKind::Static)], "{tests:?}");
        assert!(!tests.covered && tests.cover_height.is_none(), "{tests:?}");
        assert!(!tests.clear());

        let chosen = stand(&mover, &field);
        assert!(!chosen.line_point_clear, "{chosen:?}");
        assert_eq!(directions(&chosen), [(0, false), (45, true)]);
        assert_eq!(chosen.checks[0].tests, tests);
    }

    /// Q-1992 (TST-042 step 3): a point deep inside a large roofed box, more than 1 m from every wall, passes the
    /// outward runs and the walks in; only the test straight down meets the roof.
    #[test]
    fn q1992_tst_042_cover_refuses_a_point_deep_inside_a_roofed_box() {
        let mover = run_mover();
        // x −3 … 3, z 7 … 13: the point (0, 10) is 3 m from every wall.
        let field = Field::open().solid([0.0, 10.0], 3.0).roof([0.0, 10.0], 3.0, 4.0);
        let tests = mover.stand_blocks(&field, [0.0, 10.0]);
        assert_eq!(
            tests,
            StandBlocks {
                placed_y: Some(0.0),
                covered: true,
                cover_height: Some(4.0),
                ..StandBlocks::default()
            }
        );
        assert!(!tests.clear());
        let chosen = stand(&mover, &field);
        assert_eq!(directions(&chosen), [(0, false), (45, true)]);
    }

    /// Q-1992 (TST-042 step 3): a point under a slab open at its sides (an arch or a bridge) can be walked out of
    /// and into, but the test straight down meets the slab's top, so it is not clear (the cost the spec accepts).
    #[test]
    fn q1992_tst_042_cover_refuses_a_point_under_an_arch() {
        let mover = run_mover();
        let field = Field::open().slab([0.0, 10.0], 2.0, 3.0);
        let tests = mover.stand_blocks(&field, [0.0, 10.0]);
        assert_eq!((tests.outward.len(), tests.walk_in.len()), (0, 0), "{tests:?}");
        assert!(tests.covered, "{tests:?}");
        assert_eq!(tests.cover_height, Some(3.0));
        assert!(!tests.clear());
        // The slab's top is 3 m up; one at 1.9 m (within the 2 m above the feet the test stops at) does not count,
        // and neither does one beyond 100 m.
        for y in [1.9, 100.5] {
            let field = Field::open().slab([0.0, 10.0], 2.0, y);
            assert!(mover.stand_blocks(&field, [0.0, 10.0]).clear(), "{y}");
        }
    }

    /// Q-1992 (TST-042 step 3): in the open field all three tests pass at the placed height, and the point on the
    /// line is the one taken, as before.
    #[test]
    fn q1992_tst_042_open_field_passes_all_three_tests() {
        let mover = run_mover();
        let tests = mover.stand_blocks(&Field::open(), [0.0, 10.0]);
        assert_eq!(
            tests,
            StandBlocks {
                placed_y: Some(0.0),
                ..StandBlocks::default()
            }
        );
        assert!(tests.clear());
        let chosen = stand(&mover, &Field::open());
        assert!(near(chosen.point_xz, [0.0, 10.0]), "{chosen:?}");
        assert!(chosen.line_point_clear && chosen.static_checked, "{chosen:?}");
        assert_eq!(directions(&chosen), [(0, true)]);
    }

    /// Q-1992 (TST-042 step 3): with the point on the line inside a closed box (refused by the walk in) and the next
    /// direction's point deep inside a roofed one (refused by the cover test), the search takes the third, the first
    /// clear one.
    #[test]
    fn q1992_tst_042_search_moves_past_points_inside_boxes() {
        let mover = run_mover();
        let diagonal = std::f32::consts::FRAC_1_SQRT_2 * 10.0;
        let field = Field::open()
            .solid([0.0, 7.8], 3.0)
            .solid([diagonal, diagonal], 3.0)
            .roof([diagonal, diagonal], 3.0, 4.0);
        let chosen = stand(&mover, &field);
        assert_eq!(
            directions(&chosen),
            [(0, false), (45, false), (90, true)],
            "{chosen:?}"
        );
        assert!(near(chosen.point_xz, [10.0, 0.0]), "{chosen:?}");
        assert_eq!(chosen.direction_degrees.map(f32::round), Some(90.0));
        assert!(!chosen.line_point_clear);
        let [line, side, _] = chosen.checks.as_slice() else {
            panic!("{chosen:?}")
        };
        assert_eq!(walks_in(&line.tests), [(0, BlockKind::Static)], "{line:?}");
        assert!(line.tests.outward.is_empty() && !line.tests.covered, "{line:?}");
        assert!(
            side.tests.outward.is_empty() && side.tests.walk_in.is_empty(),
            "{side:?}"
        );
        assert_eq!(side.tests.cover_height, Some(4.0), "{side:?}");
    }

    /// #77: a retry avoids the heading of a run that stopped short even when nothing else blocks it.
    #[test]
    fn tst_042_run_heading_avoids_a_stopped_runs_heading() {
        let mut watch = StopWatch::default();
        watch.frame(0.2, false, 0, Vec3::ZERO, 0.0);
        watch.frame(0.0, false, 0, Vec3::ZERO, 0.0);
        let stopped = [watch.stop().unwrap()];
        let choice = choose(Vec3::ZERO, 0.0, 10.0, BODY, RULE, &[], |heading| {
            stopped_along(&stopped, heading)
        });
        let heading = choice.heading.unwrap();
        assert!((heading - 30f32.to_radians()).abs() < 1e-5, "{choice:?}");
        assert_eq!(choice.checks[0].blocked_by[0].kind, BlockKind::RunStopped);
    }
}
