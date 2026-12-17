//! TST-042A's walk: a fresh level-1 non-GM character walks its release family's route leg by leg from the profile's
//! start point, holding forward along each leg's heading (no GM move, Q-1964).

use std::path::Path;

use cs_engine::assets::Result;
use cs_platform::input::ButtonState;
use cs_profile::{Profile, ProfileSource, engine::hud::HudSettings};
use cs_world::movement::{MovementSettings, Refusal, Vec2, Vec3, angle_delta, xz};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Live, RATE, Reading, binding, paced_frame, queue_chord};

/// A leg passes when the character ends within this distance of its end.
const END_METRES: f32 = 2.0;
/// Forward is released once the character is this close to the leg's end, or has passed it.
const ARRIVE_METRES: f32 = 0.25;
/// Forward held with no movement for longer than this holds the character.
const HELD_SECONDS: f32 = 0.5;
/// A frame moving less than this is a frame without movement.
const STILL_METRES: f32 = 1e-3;
/// The time limit is this many times the leg's length over the speed.
const TIME_FACTOR: f32 = 1.5;
/// A turn towards a leg's heading is done within this angle.
const TURNED_RADIANS: f32 = 0.5_f32.to_radians();
const TURN_FRAMES: usize = 60;

/// A walk route file in the walk routes folder (Q-1959, Q-1964): its family and legs, in displayed x, z metres. The
/// walk starts where a new character stands, the profile's start point, and walks the first leg from there; a leg's
/// `from` documents where it begins, and the heading is taken from where the character stands.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    pub family: String,
    #[serde(rename = "leg")]
    pub legs: Vec<Leg>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Leg {
    pub from: [f32; 2],
    pub to: [f32; 2],
}

impl Leg {
    fn length(self) -> f32 {
        Vec2::from(self.to).distance(Vec2::from(self.from))
    }
}

impl Route {
    pub fn parse(text: &str) -> Result<Self> {
        let route: Self = toml::from_str(text)?;
        if route.family.is_empty() {
            return Err("a walk route names its family".into());
        }
        if route.legs.is_empty() {
            return Err("a walk route has at least one leg".into());
        }
        let finite = |point: [f32; 2]| point.iter().all(|value| value.is_finite());
        for (index, leg) in route.legs.iter().enumerate() {
            if !finite(leg.from) || !finite(leg.to) || leg.length() < 0.01 {
                return Err(format!("walk route leg {} has no finite length", index + 1).into());
            }
        }
        Ok(route)
    }
}

/// The release family the walk looks up its route by, and where the name came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Family {
    pub name: String,
    pub from: String,
}

/// The release family: the `client_version` of a profile `<namespace>/client` table when the package has one (a
/// package of another client version keeps its profile's name, CONV-062), else the profile's name (Q-1964).
pub(super) fn family(source: &impl ProfileSource, profile: &Profile) -> Family {
    if let Some(client) = crate::capture::client_version::table_client(source) {
        return Family {
            name: client.value,
            from: client.from,
        };
    }
    // The profile's name is its manifest's `name`.
    Family {
        name: profile
            .manifest()
            .map(|manifest| manifest.name.clone())
            .unwrap_or_default(),
        from: "profile name".into(),
    }
}

/// The index of a walk routes folder (`index.toml`): the route file, in the same folder, of each family value.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    #[serde(default)]
    families: std::collections::BTreeMap<String, String>,
}

pub(super) const INDEX: &str = "index.toml";

/// The route of `family` from the walk routes folder `dir` (Q-1959: the integration runner passes it as
/// `--walk-routes`): the file `index.toml` names for the family, which states the same family. `None` when the
/// index names no route for it.
pub(super) fn route(dir: &Path, family: &str) -> Result<Option<(String, Route)>> {
    let index = dir.join(INDEX);
    let text = std::fs::read_to_string(&index).map_err(|error| format!("{}: {error}", index.display()))?;
    let index: Index = toml::from_str(&text).map_err(|error| format!("{}: {error}", index.display()))?;
    let Some(file) = index.families.get(family) else {
        return Ok(None);
    };
    let plain = Path::new(file)
        .file_name()
        .is_some_and(|name| name == std::ffi::OsStr::new(file))
        && !file.starts_with('.');
    if !plain {
        return Err(
            format!("{INDEX}: the route of {family:?} is not a file name in the folder: {file:?}").into(),
        );
    }
    let path = dir.join(file);
    let text = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let route = Route::parse(&text).map_err(|error| format!("{file}: {error}"))?;
    if route.family != family {
        return Err(format!(
            "{file} states family {:?}, but {INDEX} names it for {family:?}",
            route.family
        )
        .into());
    }
    Ok(Some((file.clone(), route)))
}

/// Displayed coordinates and the world's: the displayed z is the world z times the profile's `hud.coords.z_sign`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Coords {
    z_sign: f32,
}

impl Coords {
    fn new(profile: &Profile) -> Self {
        Self {
            z_sign: f32::from(HudSettings::from_profile(profile).coords_z_sign),
        }
    }

    fn world(self, [x, z]: [f32; 2]) -> Vec2 {
        Vec2::new(x, z * self.z_sign)
    }

    fn shown(self, point: Vec2) -> [f32; 2] {
        [point.x, point.y * self.z_sign]
    }
}

/// How a leg ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LegEnd {
    /// The character reached the end, or passed it.
    Reached,
    /// Forward was held with no movement for longer than [`HELD_SECONDS`].
    Held,
    /// The time limit ran out first.
    TimedOut,
}

/// Watches one leg's frames while forward is held, and says when the leg ends. The decision is the walk's; the
/// positions and the refusing check are the mover's.
#[derive(Debug)]
pub(super) struct LegWatch {
    start: Vec2,
    end: Vec2,
    direction: Vec2,
    distance: f32,
    limit: f32,
    elapsed: f32,
    still: f32,
    last: Vec2,
    refusal: Option<Refusal>,
}

impl LegWatch {
    /// A leg of `length` metres walked at `speed` metres a second from `start` to `end`.
    pub fn new(length: f32, speed: f32, start: Vec2, end: Vec2) -> Self {
        let offset = end - start;
        Self {
            start,
            end,
            direction: offset.normalize_or_zero(),
            distance: offset.length(),
            limit: if speed > 0.0 {
                TIME_FACTOR * length / speed
            } else {
                0.0
            },
            elapsed: 0.0,
            still: 0.0,
            last: start,
            refusal: None,
        }
    }

    /// Takes one frame of `dt` seconds after which the character is at `position`, with the check that refused the
    /// mover's last step. Returns how the leg ended once it has.
    pub fn frame(&mut self, dt: f32, position: Vec2, refusal: Option<Refusal>) -> Option<LegEnd> {
        self.elapsed += dt;
        if position.distance(self.last) <= STILL_METRES {
            self.still += dt;
            self.refusal = refusal.or(self.refusal);
        } else {
            self.still = 0.0;
            self.refusal = None;
        }
        self.last = position;
        let along = (position - self.start).dot(self.direction);
        if position.distance(self.end) <= ARRIVE_METRES || along >= self.distance {
            Some(LegEnd::Reached)
        } else if self.still > HELD_SECONDS {
            Some(LegEnd::Held)
        } else if self.elapsed > self.limit {
            Some(LegEnd::TimedOut)
        } else {
            None
        }
    }

    /// Whether a leg that ended at `position` passes: it ends within [`END_METRES`] of the end, however it ended (a
    /// character held at a bend's parapet within that distance has reached the bend).
    pub fn passes(&self, position: Vec2) -> bool {
        position.distance(self.end) <= END_METRES
    }

    /// The check that refused the mover while the character stood still, if one did.
    pub fn refusal(&self) -> Option<Refusal> {
        self.refusal
    }

    pub fn limit(&self) -> f32 {
        self.limit
    }

    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }
}

/// What the report says about a leg that failed.
fn leg_failure(
    index: usize,
    end: LegEnd,
    shown: [f32; 2],
    refusal: Option<Refusal>,
    distance: f32,
) -> String {
    let [x, z] = shown;
    match end {
        LegEnd::Held => format!(
            "leg {index} held at {x:.1}, {z:.1}, {distance:.1} m short of its end, refused by {}",
            refusal.map_or("no recorded check", Refusal::name)
        ),
        LegEnd::TimedOut => {
            format!("leg {index} timed out at {x:.1}, {z:.1}, {distance:.1} m short of its end")
        }
        LegEnd::Reached => format!("leg {index} ended at {x:.1}, {z:.1}, {distance:.1} m from its end"),
    }
}

/// The forward speed the mover moves at now, in metres a second.
fn forward_speed(live: &Live<'_>, settings: &MovementSettings) -> Result<f32> {
    let controls = live.front.world_controls().ok_or("world controls unavailable")?;
    let mover = &controls.mover;
    let base = if mover.form.speed > 0.0 {
        mover.form.speed
    } else if mover.running {
        settings.run_speed
    } else {
        settings.walk_speed
    };
    Ok(base * controls.speed_factor().max(0.0))
}

fn mover_state(live: &Live<'_>) -> Result<(Vec3, f32, Option<Refusal>)> {
    let mover = &live
        .front
        .world_controls()
        .ok_or("world controls unavailable")?
        .mover;
    Ok((mover.position, mover.heading, mover.refusal))
}

/// Turns the character to `heading` as a click on the ground ahead would, and waits until it faces it.
fn turn_to(live: &mut Live<'_>, heading: f32) -> Result<bool> {
    let (position, ..) = mover_state(live)?;
    live.front
        .world_controls
        .as_mut()
        .ok_or("world controls unavailable")?
        .face(position + cs_world::movement::facing(heading));
    for _ in 0..TURN_FRAMES {
        if angle_delta(heading, mover_state(live)?.1).abs() < TURNED_RADIANS {
            return Ok(true);
        }
        paced_frame(live)?;
    }
    Ok(angle_delta(heading, mover_state(live)?.1).abs() < TURNED_RADIANS)
}

/// The walker as the walk needs it (Q-1964): a level-1 character without GM rights.
pub(super) fn walker_problem(level: u16, gm: bool) -> Option<String> {
    (level != 1 || gm)
        .then(|| format!("the walker is not a fresh level-1 non-GM character (level {level}, GM {gm})"))
}

/// Walks `route` leg by leg from where the character stands, its start point. Stops at the first leg that fails.
pub(super) fn walk(live: &mut Live<'_>, family: &Family, route: &Route) -> Result<Reading> {
    let profile = &live.front.content.profile;
    let coords = Coords::new(profile);
    let settings = MovementSettings::from_profile(profile);
    let chord = binding(profile, "move_forward")?;
    let level = live
        .front
        .world_player()
        .ok_or("no world character for the walk")?
        .character
        .summary
        .level;
    let gm_level = live.front.input.world.gm_level;
    let gm = i64::from(gm_level) >= profile.int("controls.gm_level").unwrap_or(1);
    if let Some(problem) = walker_problem(level, gm) {
        return Err(problem.into());
    }
    let (start, ..) = mover_state(live)?;
    let mut legs = Vec::new();
    let mut passed = true;
    let mut failure = None;
    for (index, leg) in route.legs.iter().enumerate() {
        let number = index + 1;
        let (from, ..) = mover_state(live)?;
        let from = xz(from);
        let end = coords.world(leg.to);
        let offset = end - from;
        let heading = offset.x.atan2(offset.y);
        let turned = turn_to(live, heading)?;
        let speed = forward_speed(live, &settings)?;
        let mut watch = LegWatch::new(leg.length(), speed, from, end);
        queue_chord(live, &chord, ButtonState::Pressed)?;
        let ended = loop {
            paced_frame(live)?;
            let (position, _, refusal) = mover_state(live)?;
            if let Some(ended) = watch.frame((1.0 / RATE) as f32, xz(position), refusal) {
                break ended;
            }
        };
        queue_chord(live, &chord, ButtonState::Released)?;
        paced_frame(live)?;
        let (position, ..) = mover_state(live)?;
        let height = position.y;
        let position = xz(position);
        let distance = position.distance(end);
        let leg_passed = watch.passes(position);
        let refusal = (ended == LegEnd::Held).then(|| watch.refusal()).flatten();
        legs.push(json!({
            "leg": number,
            "from": leg.from,
            "to": leg.to,
            "start": coords.shown(from),
            "start_offset_metres": from.distance(coords.world(leg.from)),
            "heading_degrees": heading.to_degrees().rem_euclid(360.0),
            "turned": turned,
            "speed_mps": speed,
            "limit_seconds": watch.limit(),
            "seconds": watch.elapsed(),
            "ended": ended,
            "position": coords.shown(position),
            "height": height,
            "distance_to_end_metres": distance,
            "refused_by": refusal.map(Refusal::name),
            "passed": leg_passed,
        }));
        if !leg_passed {
            passed = false;
            failure = Some(leg_failure(
                number,
                ended,
                coords.shown(position),
                refusal,
                distance,
            ));
            break;
        }
    }
    Ok(Reading::new(
        passed,
        json!({
            "family": family,
            "route_start": coords.shown(xz(start)),
            "walker": {"level": level, "gm_level": gm_level},
            "legs": legs,
            "legs_in_route": route.legs.len(),
            "failure": failure,
        }),
    ))
}

/// The walk's reading when it does not run: passed, saying why, and logged.
pub(super) fn skipped(family: Option<&Family>, reason: String) -> Reading {
    eprintln!("step 10 (walk) skipped: {reason}");
    Reading::new(true, json!({"family": family, "skipped": reason}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 30.0;

    /// A 10 m leg along +z walked at 2 m/s: the limit is 1.5 × 10 ÷ 2 = 7.5 s.
    fn leg() -> LegWatch {
        LegWatch::new(10.0, 2.0, Vec2::ZERO, Vec2::new(0.0, 10.0))
    }

    /// Runs `watch` with positions from `at(frame)` and refusals from `refused(frame)` until the leg ends.
    fn run(
        watch: &mut LegWatch,
        at: impl Fn(usize) -> Vec2,
        refused: impl Fn(usize) -> Option<Refusal>,
    ) -> (LegEnd, Vec2) {
        for frame in 1..10_000 {
            let position = at(frame);
            if let Some(end) = watch.frame(DT, position, refused(frame)) {
                return (end, position);
            }
        }
        panic!("the leg never ended");
    }

    #[test]
    fn tst_042a_walk_leg_passes_when_the_character_reaches_its_end_in_time() {
        let mut watch = leg();
        assert_eq!(watch.limit(), 7.5);
        let (end, position) = run(
            &mut watch,
            |frame| Vec2::new(0.0, 2.0 * DT * frame as f32),
            |_| None,
        );
        assert_eq!(end, LegEnd::Reached);
        assert!(watch.passes(position));
        assert!(watch.elapsed() <= watch.limit());
        assert_eq!(watch.refusal(), None);
    }

    #[test]
    fn tst_042a_walk_leg_times_out_when_the_character_is_too_slow() {
        let mut watch = leg();
        // Half the expected speed: 7.5 s covers 7.5 m.
        let (end, position) = run(&mut watch, |frame| Vec2::new(0.0, DT * frame as f32), |_| None);
        assert_eq!(end, LegEnd::TimedOut);
        assert!(!watch.passes(position), "{position}");
        assert!(watch.elapsed() > watch.limit());
    }

    /// Forward held with no movement for over 0.5 s fails the leg before its end, naming the check that refused the
    /// mover; each of the three checks is named.
    #[test]
    fn tst_042a_walk_leg_held_before_its_end_names_the_refusing_check() {
        for refusal in [Refusal::ObjectFace, Refusal::TerrainSlope, Refusal::GroundStep] {
            let mut watch = leg();
            // Walks 3 m in 1.5 s, then stands still with the mover refusing every step.
            let stop = 45;
            let at = |frame: usize| Vec2::new(0.0, 2.0 * DT * frame.min(stop) as f32);
            let (end, position) = run(&mut watch, at, |frame| (frame > stop).then_some(refusal));
            assert_eq!(end, LegEnd::Held, "{refusal:?}");
            assert!(!watch.passes(position));
            assert_eq!(watch.refusal(), Some(refusal));
            // Held once still for just over 0.5 s: 15 or 16 still frames, depending on rounding.
            let still = watch.elapsed() / DT - stop as f32;
            assert!((14.5..16.5).contains(&still), "{still}");
            let failure = leg_failure(3, end, [position.x, -position.y], watch.refusal(), 7.0);
            assert!(failure.starts_with("leg 3 held at 0.0, -3.0"), "{failure}");
            assert!(failure.ends_with(refusal.name()), "{failure}");
        }
    }

    /// A character held within 2 m of the leg's end (a parapet at a bend) has reached the bend.
    #[test]
    fn tst_042a_walk_leg_held_within_two_metres_of_its_end_passes() {
        let mut watch = leg();
        let stop = 130;
        let at = |frame: usize| Vec2::new(0.0, 2.0 * DT * frame.min(stop) as f32);
        let (end, position) = run(&mut watch, at, |frame| {
            (frame > stop).then_some(Refusal::ObjectFace)
        });
        assert_eq!(end, LegEnd::Held);
        assert!(watch.passes(position), "{position}");
    }

    #[test]
    fn tst_042a_walk_route_format_without_goto() -> Result<()> {
        let route = Route::parse("family = 'synthetic'\n[[leg]]\nfrom = [1.0, 2.0]\nto = [4.0, 6.0]\n")?;
        assert_eq!(route.family, "synthetic");
        assert_eq!(route.legs[0].length(), 5.0);
        // Q-1964: a route starts at the profile's start point; a GM move (`goto`) is no longer part of the format.
        for broken in [
            "family = 'synthetic'\n",
            "family = 'synthetic'\n[[leg]]\nfrom = [1.0, 2.0]\nto = [1.0, 2.0]\n",
            "family = 'synthetic'\nspeed = 3\n[[leg]]\nfrom = [1.0, 2.0]\nto = [4.0, 6.0]\n",
            "family = 'synthetic'\ngoto = [1.0, 2.0]\n[[leg]]\nfrom = [1.0, 2.0]\nto = [4.0, 6.0]\n",
        ] {
            assert!(Route::parse(broken).is_err(), "{broken}");
        }
        Ok(())
    }

    /// Q-1959: a walk routes folder maps the family value a package states to a route file through its index.
    #[test]
    fn tst_042a_walk_routes_folder_maps_families_through_its_index() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let route = "family = 'synthetic-a'\n[[leg]]\nfrom = [0.0, 0.0]\nto = [0.0, 5.0]\n";
        std::fs::write(dir.path().join("a.toml"), route)?;
        std::fs::write(dir.path().join("b.toml"), route)?;
        std::fs::write(
            dir.path().join(INDEX),
            "[families]\n'synthetic-a' = 'a.toml'\n'synthetic-b' = 'b.toml'\n'synthetic-c' = '../a.toml'\n",
        )?;
        let (file, found) = super::route(dir.path(), "synthetic-a")?.ok_or("route missing")?;
        assert_eq!(file, "a.toml");
        assert_eq!(found.legs.len(), 1);
        assert!(super::route(dir.path(), "synthetic-d")?.is_none());
        // A file stating another family, and a path out of the folder, are refused.
        assert!(super::route(dir.path(), "synthetic-b").is_err());
        assert!(super::route(dir.path(), "synthetic-c").is_err());
        Ok(())
    }

    /// Q-1964: the walk is a fresh level-1 character without GM rights.
    #[test]
    fn tst_042a_walker_is_a_fresh_level_one_non_gm_character() {
        assert_eq!(walker_problem(1, false), None);
        assert!(walker_problem(2, false).is_some_and(|problem| problem.contains("level 2")));
        assert!(walker_problem(1, true).is_some_and(|problem| problem.contains("GM true")));
    }

    #[test]
    fn tst_042a_displayed_z_follows_the_profile_sign() {
        let coords = Coords { z_sign: -1.0 };
        assert_eq!(coords.world([12.0, 34.0]), Vec2::new(12.0, -34.0));
        assert_eq!(coords.shown(Vec2::new(12.0, -34.0)), [12.0, 34.0]);
    }
}
