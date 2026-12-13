//! The viewer's stage: the previewed mesh or character standing on a zone's terrain, under that zone's sky, sun,
//! moon, fog and lighting at a chosen hour. The stage is an entered [`WorldScene`] with the previewed object as its
//! only placed object, so it shares the world renderer and its lighting with the viewer's zone mode.

use std::time::Duration;

use cs_engine::assets::{Assets, Result};
use cs_engine::scene::camera::{Aabb, Camera, CameraMode};
use cs_engine::scene::{Object, WorldControlEdits, WorldEntry, WorldFrame, WorldScene};
use cs_formats::environment::{Preset, Role};
use cs_platform::window::PixelSize;
use cs_profile::ProfileValue;
use cs_render::RenderOptions;
use cs_render::passes::PreparedScene;
use cs_world::environment::WeatherState;
use cs_world::terrain::Terrain;
use cs_world::zone::Zones;
use glam::{Vec2, Vec3};

/// The profile's start placements (CHA-011): `[{ nation, zone, position = [x, z] }]`.
const START: &str = "characters.start";
/// The latest hour the clock takes; 24 is midnight again.
const LAST_HOUR: f64 = 23.9999;
/// How far the stage clock may drift from the chosen hour before the stage sets it again, in hours.
const HOUR_DRIFT: f64 = 1.0 / 60.0;
/// The slowest clock the world controls offer; the stage runs its clock at this scale so the chosen hour holds.
const HELD_CLOCK_SCALE: f64 = 0.01;

/// Which zone the stage stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageZone {
    /// The profile's start zone, or the zone with the lowest ID.
    #[default]
    Start,
    Id(u32),
}

/// Where and when the stage stands, from `viewer.stage_*` or `--stage`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageSpec {
    pub zone: StageZone,
    /// Ground point `[x, z]` in metres; `None` is the zone's start point or the terrain's centre.
    pub position: Option<[f32; 2]>,
    /// Hour of the game day, 0 to 24.
    pub hour: f64,
    /// Whether the zone's precipitation is on.
    pub weather: bool,
}

impl Default for StageSpec {
    fn default() -> Self {
        Self {
            zone: StageZone::Start,
            position: None,
            hour: 12.0,
            weather: false,
        }
    }
}

/// A parsed `--stage`: the zone, the ground point if given and the hour if given.
pub type StageArgParts = (StageZone, Option<[f32; 2]>, Option<f64>);

/// `--stage <zone>[:x,z][@hour]`, where `<zone>` is a zone ID or `start`.
pub fn parse_stage_arg(value: &str) -> std::result::Result<StageArgParts, String> {
    let usage = || format!("--stage needs <zone|start>[:x,z][@hour], got {value:?}");
    let (place, hour) = match value.split_once('@') {
        Some((place, hour)) => (
            place,
            Some(parse_hour(hour).map_err(|error| format!("--stage: {error}"))?),
        ),
        None => (value, None),
    };
    let (zone, position) = match place.split_once(':') {
        Some((zone, position)) => (
            zone,
            Some(parse_position(position).map_err(|error| format!("--stage: {error}"))?),
        ),
        None => (place, None),
    };
    let zone = match zone {
        "start" => StageZone::Start,
        id => StageZone::Id(
            id.parse::<u16>()
                .ok()
                .filter(|&id| id > 0)
                .map(u32::from)
                .ok_or_else(usage)?,
        ),
    };
    Ok((zone, position, hour))
}

/// A ground point written `x,z`, in metres.
pub fn parse_position(text: &str) -> std::result::Result<[f32; 2], String> {
    let coordinate = |text: &str| text.trim().parse::<f32>().ok().filter(|value| value.is_finite());
    text.split_once(',')
        .and_then(|(x, z)| Some([coordinate(x)?, coordinate(z)?]))
        .ok_or_else(|| format!("a stage position is x,z in metres, got {text:?}"))
}

/// An hour of the game day, 0 to 24.
pub fn parse_hour(text: &str) -> std::result::Result<f64, String> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|hour| (0.0..=24.0).contains(hour))
        .ok_or_else(|| format!("a stage hour is 0 to 24, got {text:?}"))
}

/// The package's start zone and point: the first `characters.start` record whose zone is in the zones table, with
/// its position if it has one; else the zone with the lowest ID, without a point.
pub fn start_point(records: &[ProfileValue], zones: &[u32]) -> Option<(u32, Option<[f32; 2]>)> {
    let listed = records.iter().find_map(|record| {
        let ProfileValue::Record(fields) = record else {
            return None;
        };
        let ProfileValue::Int(zone) = fields.get("zone")? else {
            return None;
        };
        let zone = u32::try_from(*zone).ok().filter(|zone| zones.contains(zone))?;
        let position = match fields.get("position") {
            Some(ProfileValue::List(point)) => match point.as_slice() {
                [ProfileValue::Float(x), ProfileValue::Float(z)] => Some([*x as f32, *z as f32]),
                _ => None,
            },
            _ => None,
        };
        Some((zone, position))
    });
    listed.or_else(|| zones.iter().min().map(|&zone| (zone, None)))
}

/// The zone and ground point a stage spec names. A point given with the spec wins; the start zone brings its start
/// point; any other zone stands at its terrain's centre (`None`).
pub fn resolve(
    spec: &StageSpec,
    records: &[ProfileValue],
    zones: &[u32],
) -> std::result::Result<(u32, Option<[f32; 2]>), String> {
    let start = start_point(records, zones);
    let (zone, start_position) = match spec.zone {
        StageZone::Start => start.ok_or("the package has no zones for a stage")?,
        StageZone::Id(id) if zones.contains(&id) => (
            id,
            start.filter(|(zone, _)| *zone == id).and_then(|(_, point)| point),
        ),
        StageZone::Id(id) => return Err(format!("unknown stage zone {id}")),
    };
    Ok((zone, spec.position.or(start_position)))
}

/// The centre of the terrain's sample grid, `[x, z]`.
pub fn terrain_centre(terrain: &Terrain) -> Vec2 {
    let header = terrain.asset().header;
    let span = f64::from(header.cell_size) * f64::from(header.samples_per_side.saturating_sub(1));
    Vec2::from(header.origin) + Vec2::splat((span * 0.5) as f32)
}

/// The ground point under `xz` (or the terrain's centre) on the terrain surface.
pub fn ground(terrain: &Terrain, xz: Option<[f32; 2]>) -> std::result::Result<Vec3, String> {
    let point = xz.map_or_else(|| terrain_centre(terrain), Vec2::from);
    let height = terrain
        .height_at(point)
        .ok_or_else(|| format!("stage position {},{} is off the terrain", point.x, point.y))?;
    Ok(Vec3::new(point.x, height, point.y))
}

/// The weather for weather off (the zone's base preset at its lowest intensity) or on (the first preset with rain,
/// snow or petals, else the first wet one, at its highest intensity). `None` when the zone has no such preset.
pub fn weather(presets: &[Preset], on: bool) -> Option<WeatherState> {
    let state = |preset: &Preset, intensity: f32| WeatherState {
        preset: preset.id,
        intensity,
    };
    if on {
        presets
            .iter()
            .find(|preset| preset.rain.is_some() || preset.snow.is_some() || preset.petals.is_some())
            .or_else(|| presets.iter().find(|preset| preset.role == Role::Wet))
            .map(|preset| state(preset, preset.intensity[1]))
    } else {
        presets
            .iter()
            .find(|preset| preset.role == Role::Base)
            .or_else(|| presets.iter().find(|preset| preset.role == Role::Clear))
            .map(|preset| state(preset, preset.intensity[0]))
    }
}

/// The hour the stage clock shows for `hour`: 24 is midnight, 0.
fn clock_hour(hour: f64) -> f64 {
    hour.rem_euclid(24.0).min(LAST_HOUR)
}

/// An entered stage and what it was entered with.
#[derive(Debug)]
pub struct Stage {
    /// The requested stage; the View panel edits it.
    pub spec: StageSpec,
    /// Off keeps the plain preview.
    pub enabled: bool,
    world: Option<WorldScene>,
    /// The spec the world and object were last placed for, and the ground point.
    placed: Option<(StageSpec, u32, Vec3)>,
    /// The hour and weather last applied to the world.
    applied: Option<(f64, bool)>,
}

impl Stage {
    pub fn new(spec: StageSpec, enabled: bool) -> Self {
        Self {
            spec,
            enabled,
            world: None,
            placed: None,
            applied: None,
        }
    }

    /// The entered stage zone, while the stage is on.
    pub fn world(&self) -> Option<&WorldScene> {
        self.world.as_ref().filter(|_| self.enabled)
    }

    /// The zone and ground point the object stands at.
    pub fn placed(&self) -> Option<(u32, Vec3)> {
        self.placed.map(|(_, zone, point)| (zone, point))
    }

    /// Leaves the stage zone, dropping its world.
    pub fn leave(&mut self) {
        self.world = None;
        self.placed = None;
        self.applied = None;
    }

    /// Enters the stage zone and places `object` on its ground when the stage spec or the object changed, then
    /// applies the hour and weather. On a new placement it frames the object from the camera's side in orbit mode.
    ///
    /// # Errors
    /// Returns an error when the zone cannot be entered, the point is off its terrain or the clock refuses the hour.
    pub fn sync(
        &mut self,
        context: StageContext<'_>,
        camera: &mut Camera,
        object: Option<&mut Object>,
        reframe: bool,
    ) -> Result<()> {
        let StageContext {
            zones,
            assets,
            options,
            size,
        } = context;
        if !self.enabled {
            self.leave();
            return Ok(());
        }
        let moved = self
            .placed
            .is_none_or(|(spec, ..)| (spec.zone, spec.position) != (self.spec.zone, self.spec.position));
        if moved {
            let ids: Vec<u32> = zones.iter().map(|row| row.id).collect();
            let records = assets.profile.profile.list(START).unwrap_or_default();
            let (zone, position) = resolve(&self.spec, records, &ids)?;
            let mode = camera.mode;
            let entered = WorldScene::enter(
                &mut self.world,
                zones,
                zone,
                assets,
                camera,
                WorldEntry {
                    options,
                    size,
                    preserve_camera: true,
                    capture: None,
                    objects: object.as_deref().map(std::slice::from_ref).unwrap_or_default(),
                },
            );
            if let Err(error) = entered {
                self.leave();
                return Err(format!("stage zone {zone}: {error}").into());
            }
            camera.mode = mode;
            let world = self.world.as_mut().ok_or("no stage zone")?;
            let point = ground(world.terrain(), position)?;
            self.placed = Some((self.spec, zone, point));
            self.applied = None;
            world.edit_controls(|controls, _| {
                controls.clock_scale = HELD_CLOCK_SCALE;
                WorldControlEdits {
                    clock_scale_changed: true,
                    ..WorldControlEdits::default()
                }
            })?;
        }
        let Some((_, _, point)) = self.placed else {
            return Ok(());
        };
        if let Some(object) = object {
            object.placement.position = point;
            if moved || reframe {
                frame_object(camera, object);
            }
        } else if moved || reframe {
            let mut framed = camera.clone();
            framed.mode = CameraMode::Orbit;
            framed.frame_bounds(Aabb::new(
                point - Vec3::new(1.0, 0.0, 1.0),
                point + Vec3::new(1.0, 2.0, 1.0),
            ));
            *camera = framed;
        }
        self.apply_time_and_weather()
    }

    /// Sets the stage hour when it changed or the clock has drifted from it, and the weather when it changed.
    fn apply_time_and_weather(&mut self) -> Result<()> {
        let Some(world) = self.world.as_mut() else {
            return Ok(());
        };
        let hour = clock_hour(self.spec.hour);
        let weather_on = self.spec.weather;
        let applied = self.applied;
        world.edit_controls(|_, state| {
            let drifted = (state.hour - hour).abs() > HOUR_DRIFT;
            let set_hour = !state.clock_locked && (drifted || applied.is_none_or(|(old, _)| old != hour));
            let set_weather = applied.is_none_or(|(_, old)| old != weather_on);
            WorldControlEdits {
                hour: set_hour.then_some(hour),
                clock_scale_changed: false,
                weather: set_weather.then(|| weather(state.presets, weather_on)).flatten(),
            }
        })?;
        self.applied = Some((hour, weather_on));
        Ok(())
    }

    /// ENG-013: the stage's tick. The previewed character's controllers and cloak advance from the stage camera's
    /// view, then the zone and the object's attached effects advance by `dt`.
    ///
    /// # Errors
    /// Returns an error when the character or the zone cannot advance.
    pub fn tick(
        &mut self,
        assets: &Assets,
        camera: &mut Camera,
        objects: &mut [Object],
        size: PixelSize,
        dt: Duration,
    ) -> Result<()> {
        let Some(world) = self.world.as_mut().filter(|_| self.enabled) else {
            return Ok(());
        };
        let view = world.update_view(size, assets, camera)?;
        for object in &mut *objects {
            if let cs_engine::scene::Preview::Character(character) = &mut object.preview {
                character.update_preview(assets, &view, object.placement, dt)?;
            }
        }
        world.settle_with(size, assets, camera, (dt, None), objects)?;
        self.apply_time_and_weather()
    }

    /// The stage's draw: the zone and the placed object as the tick left them.
    ///
    /// # Errors
    /// Returns an error when the world frame cannot be prepared.
    pub fn draw(
        &mut self,
        assets: &Assets,
        camera: &mut Camera,
        objects: &mut [Object],
        size: PixelSize,
        grid: bool,
    ) -> Result<PreparedScene> {
        let world = self.world.as_mut().ok_or("the stage has no zone")?;
        // ANI-050: the tick advances a staged character; the draw only poses it, also before the first tick.
        for object in &mut *objects {
            if let cs_engine::scene::Preview::Character(character) = &mut object.preview {
                character.hold_preview();
            }
        }
        // The View panel's grid shows the zone's cell grid on the stage.
        world.edit_controls(|controls, _| {
            controls.debug.cells = grid;
            WorldControlEdits::default()
        })?;
        world.prepare_with(
            size,
            assets,
            camera,
            Duration::ZERO,
            WorldFrame {
                objects,
                draw_only: true,
                ..WorldFrame::default()
            },
        )
    }
}

/// What entering a stage zone needs from the viewer.
pub struct StageContext<'a> {
    pub zones: &'a Zones,
    pub assets: &'a mut Assets,
    pub options: RenderOptions,
    pub size: PixelSize,
}

/// Frames the object's bounds at its placement in orbit mode, keeping the camera's direction.
pub fn frame_object(camera: &mut Camera, object: &Object) {
    let bounds = object.preview.bounds();
    let at = object.placement.position;
    camera.mode = CameraMode::Orbit;
    camera.frame_bounds(Aabb::new(bounds.min + at, bounds.max + at));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn start(zone: i64, position: Option<[f64; 2]>) -> ProfileValue {
        let mut fields = BTreeMap::from([
            ("nation".to_owned(), ProfileValue::Int(1)),
            ("zone".to_owned(), ProfileValue::Int(zone)),
        ]);
        if let Some([x, z]) = position {
            fields.insert(
                "position".to_owned(),
                ProfileValue::List(vec![ProfileValue::Float(x), ProfileValue::Float(z)]),
            );
        }
        ProfileValue::Record(fields)
    }

    // Issue #82: `--stage <zone>[:x,z][@hour]` takes a zone ID or `start`, an optional ground point and an optional
    // hour from 0 to 24; anything else is refused with the form.
    #[test]
    fn viewer_stage_argument_parses_zone_point_and_hour() {
        assert_eq!(parse_stage_arg("start"), Ok((StageZone::Start, None, None)));
        assert_eq!(parse_stage_arg("21"), Ok((StageZone::Id(21), None, None)));
        assert_eq!(
            parse_stage_arg("21:512.5,-340"),
            Ok((StageZone::Id(21), Some([512.5, -340.0]), None))
        );
        assert_eq!(
            parse_stage_arg("21@14.5"),
            Ok((StageZone::Id(21), None, Some(14.5)))
        );
        assert_eq!(
            parse_stage_arg("start:1, 2@24"),
            Ok((StageZone::Start, Some([1.0, 2.0]), Some(24.0)))
        );
        for bad in [
            "", "0", "65536", "zone", "21:", "21:1", "21:1,z", "21:1,2,3", "21@", "21@25", "21@-1",
            "21@noon", "21:inf,0", "21@NaN",
        ] {
            assert!(parse_stage_arg(bad).is_err(), "{bad:?} was accepted");
        }
    }

    // Issue #82: the stage defaults to the profile's start zone and point (the first `characters.start` record whose
    // zone exists), else the lowest zone ID at its terrain's centre; a point given with the stage wins, and another
    // zone stands at its own centre.
    #[test]
    fn viewer_stage_defaults_to_the_profile_start_zone_and_point() {
        let zones = [7, 3, 5];
        let records = [
            start(9, Some([1.0, 1.0])),
            start(5, Some([10.0, -20.0])),
            start(3, None),
        ];
        assert_eq!(start_point(&records, &zones), Some((5, Some([10.0, -20.0]))));
        assert_eq!(start_point(&records[2..], &zones), Some((3, None)));
        assert_eq!(start_point(&[], &zones), Some((3, None)));
        assert_eq!(start_point(&records[..1], &zones), Some((3, None)));
        assert_eq!(start_point(&records, &[]), None);

        let spec = StageSpec::default();
        assert_eq!(resolve(&spec, &records, &zones), Ok((5, Some([10.0, -20.0]))));
        let given = StageSpec {
            position: Some([4.0, 4.0]),
            ..spec
        };
        assert_eq!(resolve(&given, &records, &zones), Ok((5, Some([4.0, 4.0]))));
        let other = StageSpec {
            zone: StageZone::Id(7),
            ..spec
        };
        assert_eq!(resolve(&other, &records, &zones), Ok((7, None)));
        let named_start = StageSpec {
            zone: StageZone::Id(5),
            ..spec
        };
        assert_eq!(
            resolve(&named_start, &records, &zones),
            Ok((5, Some([10.0, -20.0])))
        );
        let missing = StageSpec {
            zone: StageZone::Id(4),
            ..spec
        };
        assert!(resolve(&missing, &records, &zones).is_err());
        assert!(resolve(&spec, &records, &[]).is_err());
    }

    // Issue #82: weather off is the zone's base preset at its lowest intensity; on is the first preset with
    // precipitation, else the first wet one, at its highest. Hour 24 is midnight.
    #[test]
    fn viewer_stage_weather_and_hour_choices() {
        let preset = |id, role| Preset {
            id,
            role,
            intensity: [10.0, 90.0],
            scale: 1.0,
            visibility: [1.0, 0.0],
            rain: None,
            snow: None,
            petals: None,
            lightning: None,
        };
        let presets = [
            preset(4, Role::Clear),
            preset(2, Role::Wet),
            preset(1, Role::Base),
        ];
        assert_eq!(
            weather(&presets, false),
            Some(WeatherState {
                preset: 1,
                intensity: 10.0
            })
        );
        assert_eq!(
            weather(&presets, true),
            Some(WeatherState {
                preset: 2,
                intensity: 90.0
            })
        );
        assert_eq!(weather(&presets[..1], false).map(|state| state.preset), Some(4));
        assert_eq!(weather(&presets[..1], true), None);
        assert_eq!(clock_hour(24.0), 0.0);
        assert_eq!(clock_hour(6.5), 6.5);
        assert_eq!(clock_hour(23.99999), LAST_HOUR);
    }
}
