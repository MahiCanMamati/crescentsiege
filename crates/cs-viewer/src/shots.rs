//! Scripted stage captures without a window: `--capture-shots <shots.toml> --out-dir <dir>`.
//!
//! Each shot stands one model on a zone's ground (the viewer's stage, drawn by the world renderer), plays a clip
//! sequence and orbits a camera framed on the model. Frames are written as PNGs at a fixed frame rate, each one step
//! of `1 / fps` seconds after the last, so the output does not depend on the machine's speed. No panels, grid or
//! cursor are drawn.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cs_engine::assets::{Assets, ReleaseProfile, Result, RuntimeProfile};
use cs_engine::scene::camera::{Camera, CameraMode};
use cs_engine::scene::character::{AnimationSource, Character, CharacterAction, LoopMode};
use cs_engine::scene::{CLEAR, Object, Preview, zones_for_release};
use cs_formats::character::ClipTable;
use cs_pack_core::{AssetId, AssetKind, Resolver};
use cs_platform::window::PixelSize;
use cs_profile::engine::items::ItemAudience;
use cs_profile::engine::looks::{DEFAULT_HAIR_SLOT, HAIR_SLOT};
use cs_render::{GpuDevice, OffscreenTarget, RenderSettings};
use cs_world::items::ItemCatalog;
use cs_world::looks::{Appearance, LookSource, LooksTable};
use serde::Deserialize;

use crate::stage::{Stage, StageContext, StageSpec, StageZone};

/// The largest shot file read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The longest shot, in seconds.
const MAX_SHOT_SECONDS: f64 = 3600.0;
/// The camera's elevation when the shot gives no height, in radians below the horizon.
const DEFAULT_PITCH: f32 = -0.2;

/// A shot file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShotFile {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(rename = "shot")]
    pub shots: Vec<Shot>,
}

fn default_width() -> u32 {
    1920
}

fn default_height() -> u32 {
    1080
}

fn default_fps() -> u32 {
    60
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shot {
    /// Names the shot's frame folder; `shot-<n>` when absent.
    pub name: Option<String>,
    #[serde(default)]
    pub stage: StageInput,
    pub model: ModelInput,
    #[serde(default)]
    pub clips: Vec<ClipStep>,
    /// The shot's length; the clip sequence's length when absent. The last step holds its pose to the end.
    pub seconds: Option<f64>,
    #[serde(default)]
    pub camera: CameraInput,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageInput {
    /// Zone ID; the profile's start zone when absent.
    pub zone: Option<u32>,
    /// Ground point `[x, z]` in metres; the start point or the terrain's centre when absent.
    pub position: Option<[f32; 2]>,
    /// Hour of the game day, 0 to 24; noon when absent.
    pub hour: Option<f64>,
    #[serde(default)]
    pub weather: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInput {
    /// A mesh or character asset, such as a monster or NPC `.cschr`.
    pub asset: Option<String>,
    /// A player model: race and class choose the looks row the game dresses with.
    pub race: Option<u32>,
    pub class: Option<u32>,
    /// Worn items by equipment slot, as the game dresses a player.
    #[serde(default)]
    pub equipment: Vec<Worn>,
    pub face: Option<u32>,
    pub hair: Option<u32>,
    /// Facing in degrees, counter-clockwise from +Z seen from above.
    #[serde(default)]
    pub heading: f32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worn {
    pub slot: u8,
    pub item: u32,
}

/// One step of a clip sequence: a clip index of the character asset.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipStep {
    pub clip: usize,
    /// Plays the clip, looping as authored, this many seconds; without it the clip plays once through.
    pub seconds: Option<f64>,
    /// Then holds the last pose this many seconds.
    #[serde(default)]
    pub hold: f64,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraInput {
    /// Times the distance that frames the model's bounds.
    #[serde(default = "one")]
    pub distance: f32,
    /// Eye height above the model's ground point in metres; a slightly raised view when absent.
    pub height: Option<f32>,
    /// Start angle in degrees around the model, 0 in front of it, counter-clockwise seen from above.
    #[serde(default)]
    pub yaw: f32,
    /// Orbit speed in degrees per second; 0 keeps the camera still.
    #[serde(default)]
    pub orbit: f32,
}

impl Default for CameraInput {
    fn default() -> Self {
        Self {
            distance: 1.0,
            height: None,
            yaw: 0.0,
            orbit: 0.0,
        }
    }
}

fn one() -> f32 {
    1.0
}

impl ShotFile {
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        let file: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        if file.shots.is_empty() {
            return Err("a shot file needs at least one [[shot]]".into());
        }
        if !(1..=PixelSize::MAX_DIMENSION).contains(&file.width)
            || !(1..=PixelSize::MAX_DIMENSION).contains(&file.height)
        {
            return Err(format!(
                "width and height must be 1 to {}",
                PixelSize::MAX_DIMENSION
            ));
        }
        if !(1..=240).contains(&file.fps) {
            return Err("fps must be 1 to 240".into());
        }
        for (index, shot) in file.shots.iter().enumerate() {
            shot.check()
                .map_err(|error| format!("shot {}: {error}", index + 1))?;
        }
        Ok(file)
    }
}

impl Shot {
    fn check(&self) -> std::result::Result<(), String> {
        let model = &self.model;
        match (&model.asset, model.race, model.class) {
            (Some(_), None, None)
                if model.equipment.is_empty() && model.face.is_none() && model.hair.is_none() => {}
            (Some(_), ..) => return Err("model: give asset, or race and class with equipment".into()),
            (None, Some(_), Some(_)) => {}
            (None, ..) => return Err("model needs asset, or race and class".into()),
        }
        if self.stage.zone == Some(0) {
            return Err("stage.zone must be a zone ID from 1".into());
        }
        if let Some(hour) = self.stage.hour
            && !(0.0..=24.0).contains(&hour)
        {
            return Err("stage.hour must be 0 to 24".into());
        }
        if self
            .stage
            .position
            .is_some_and(|point| !point.iter().all(|v| v.is_finite()))
        {
            return Err("stage.position must be finite".into());
        }
        let seconds = |value: f64| value.is_finite() && (0.0..=MAX_SHOT_SECONDS).contains(&value);
        for step in &self.clips {
            if !step.seconds.is_none_or(seconds) || !seconds(step.hold) {
                return Err(format!(
                    "clip {}: seconds and hold must be 0 to {MAX_SHOT_SECONDS}",
                    step.clip
                ));
            }
        }
        if !self.seconds.is_none_or(|value| seconds(value) && value > 0.0) {
            return Err(format!("seconds must be above 0 and at most {MAX_SHOT_SECONDS}"));
        }
        if self.clips.is_empty() && self.seconds.is_none() {
            return Err("a shot without clips needs seconds".into());
        }
        let camera = self.camera;
        if !(camera.distance.is_finite() && camera.distance > 0.0)
            || !camera.yaw.is_finite()
            || !camera.orbit.is_finite()
            || !camera.height.is_none_or(f32::is_finite)
            || !model.heading.is_finite()
        {
            return Err("camera distance must be above 0; angles and heights finite".into());
        }
        Ok(())
    }

    fn spec(&self) -> StageSpec {
        StageSpec {
            zone: self.stage.zone.map_or(StageZone::Start, StageZone::Id),
            position: self.stage.position,
            hour: self.stage.hour.unwrap_or(12.0),
            weather: self.stage.weather,
        }
    }
}

/// One clip step on the frame grid: from `start`, play the clip for `play` frames (once and hold, or looping as
/// authored), then hold its pose for `hold` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub clip: usize,
    pub once: bool,
    pub start: u64,
    pub play: u64,
    pub hold: u64,
}

/// The clip sequence on the frame grid and the shot's frame count. A clip without `seconds` plays once through: its
/// frame span at its authored rate.
pub fn plan(
    shot: &Shot,
    clips: Option<&ClipTable>,
    fps: u32,
) -> std::result::Result<(Vec<Segment>, u64), String> {
    let frames = |seconds: f64| (seconds * f64::from(fps)).round() as u64;
    let mut start = 0;
    let mut segments = Vec::with_capacity(shot.clips.len());
    for step in &shot.clips {
        let table = clips.ok_or("clips need a character model")?;
        let clip = table.get(step.clip).ok_or_else(|| {
            format!(
                "clip {} is not in the character's {} clips",
                step.clip,
                table.clips().len()
            )
        })?;
        let once_seconds = if clip.rate > 0.0 {
            f64::from((clip.end - clip.start).max(0.0)) / f64::from(clip.rate)
        } else {
            0.0
        };
        let segment = Segment {
            clip: step.clip,
            once: step.seconds.is_none(),
            start,
            play: frames(step.seconds.unwrap_or(once_seconds)),
            hold: frames(step.hold),
        };
        start += segment.play + segment.hold;
        segments.push(segment);
    }
    let total = shot.seconds.map_or(start, frames).max(1);
    Ok((segments, total))
}

/// The clip actions that put the character into `segment` at frame `frame`, if one starts or turns to its hold
/// there.
fn actions_at(segments: &[Segment], frame: u64, playing: bool) -> Vec<CharacterAction> {
    let mut actions = Vec::new();
    for segment in segments {
        if frame == segment.start {
            if !playing {
                actions.push(CharacterAction::PlayPause);
            }
            actions.push(CharacterAction::Loop(if segment.once {
                LoopMode::Once
            } else {
                LoopMode::Authored
            }));
            actions.push(CharacterAction::Clip(segment.clip));
        }
        // A looping step holds by pausing; a once step already holds its last frame.
        if segment.hold > 0 && !segment.once && frame == segment.start + segment.play {
            actions.push(CharacterAction::PlayPause);
        }
    }
    actions
}

/// The camera for `seconds` into the shot: orbiting `target` at `distance`, from `yaw` (radians, 0 in front of a
/// model with `heading`) plus the orbit, with the eye `height` above `ground` when given.
fn shot_camera(
    base: &Camera,
    input: CameraInput,
    (target, ground, distance): (glam::Vec3, f32, f32),
    heading: f32,
    seconds: f64,
) -> Camera {
    let mut camera = base.clone();
    camera.mode = CameraMode::Orbit;
    camera.target = target;
    camera.distance = distance * input.distance;
    let orbit = (f64::from(input.orbit) * seconds).to_radians() as f32;
    // Yaw π looks along -Z, at the front of a model facing +Z.
    camera.yaw = std::f32::consts::PI + heading + input.yaw.to_radians() + orbit;
    camera.pitch = input.height.map_or(DEFAULT_PITCH, |height| {
        let drop = target.y - (ground + height);
        (drop / camera.distance).clamp(-0.99, 0.99).asin()
    });
    camera.rotate(0.0, 0.0);
    camera
}

/// Writes every shot's frames under `out`, one folder per shot.
pub fn run(
    file: &Path,
    out: &Path,
    resolver: Arc<Resolver>,
    profile: RuntimeProfile,
    settings: RenderSettings,
) -> Result<()> {
    let text = read_limited(file)?;
    let shots = ShotFile::parse(&text).map_err(|error| format!("{}: {error}", file.display()))?;
    let zones = zones_for_release(&resolver, &profile)?.ok_or("the stage needs the package's zones table")?;
    let size = PixelSize::new(shots.width, shots.height);
    let options = settings.render_options(profile.render);
    let gpu = GpuDevice::headless()?;
    let mut assets = Assets::new(gpu.clone(), resolver, profile, &settings)?;
    let mut output = OffscreenTarget::with_device(&gpu, size, options)?;
    let step = Duration::from_secs_f64(1.0 / f64::from(shots.fps));
    for (index, shot) in shots.shots.iter().enumerate() {
        let name = shot
            .name
            .clone()
            .unwrap_or_else(|| format!("shot-{:02}", index + 1));
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return Err(format!("shot {}: name {name:?} is not a folder name", index + 1).into());
        }
        let folder = out.join(&name);
        fs::create_dir_all(&folder)?;
        let frames = (|| -> Result<u64> {
            let mut object = load_model(&mut assets, &shot.model)?;
            object.placement.heading = shot.model.heading.to_radians();
            let clips = match &object.preview {
                Preview::Character(character) => Some(character.clips()),
                Preview::Geometry(_) => None,
            };
            let (segments, total) = plan(shot, clips, shots.fps)?;
            let mut stage = Stage::new(shot.spec(), true);
            let mut camera = Camera::default();
            stage.sync(
                StageContext {
                    zones: &zones,
                    assets: &mut assets,
                    options,
                    size,
                },
                &mut camera,
                Some(&mut object),
                true,
            )?;
            let (_, ground) = stage.placed().ok_or("the stage placed no model")?;
            let framing = (camera.target, ground.y, camera.distance);
            let heading = object.placement.heading;
            let objects = std::slice::from_mut(&mut object);
            for frame in 0..total {
                if frame > 0 {
                    stage.tick(&assets, &mut camera, objects, size, step)?;
                }
                if let Some(object) = objects.first_mut()
                    && let Preview::Character(character) = &mut object.preview
                {
                    for action in actions_at(&segments, frame, character.playing()) {
                        character.apply(&mut assets, action)?;
                    }
                }
                let seconds = frame as f64 / f64::from(shots.fps);
                camera = shot_camera(&camera, shot.camera, framing, heading, seconds);
                let prepared = stage.draw(&assets, &mut camera, objects, size, false)?;
                output.render(CLEAR, |pass| prepared.present(pass))?;
                let image = output.read_back()?;
                cs_engine::capture::images::write_png(&folder.join(format!("{frame:05}.png")), &image)
                    .map_err(|error| format!("frame {frame}: {error}"))?;
            }
            Ok(total)
        })()
        .map_err(|error| format!("shot {} ({name}): {error}", index + 1))?;
        println!(
            "ok {name}: {frames} frames at {} fps in {}",
            shots.fps,
            folder.display()
        );
        assets.prune();
    }
    Ok(())
}

fn read_limited(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut text = String::new();
    fs::File::open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("{} is larger than {MAX_FILE_BYTES} bytes", path.display()).into());
    }
    Ok(text)
}

/// The shot's model: an asset as the browser opens it, or a player dressed as the game dresses one: the looks row
/// of the race and class, its face and hair, and the worn items (ITM-052, `LooksTable::dress`).
fn load_model(assets: &mut Assets, model: &ModelInput) -> Result<Object> {
    if let Some(asset) = &model.asset {
        let id: AssetId = asset.parse()?;
        let kind = assets
            .resolver
            .get(&id)
            .ok_or_else(|| format!("no asset {asset}"))?
            .entry()
            .kind;
        if !matches!(kind, AssetKind::Mesh | AssetKind::Character) {
            return Err(format!("{asset} is not a mesh or character").into());
        }
        return Ok(Preview::load(assets, &id, kind)?.into());
    }
    let (Some(race), Some(class)) = (model.race, model.class) else {
        return Err("model needs asset, or race and class".into());
    };
    let look = assets
        .profile
        .profile
        .front_data()
        .creation
        .looks(race, class)
        .ok_or_else(|| format!("no looks row for race {race} and class {class}"))?;
    let source = ReleaseProfile(&assets.resolver);
    let looks = LooksTable::open_from(assets.profile.profile.tables(), &source)?;
    let items = ItemCatalog::open((*assets.profile.items).clone(), &source, ItemAudience::Client)?;
    let row = looks.get(look).ok_or_else(|| format!("no looks row {look}"))?;
    let id: AssetId = row.character.parse()?;
    let mut descriptor = Character::read_descriptor(assets, &id)?;
    if row.hair_pattern.is_none() {
        let hair = assets.profile.profile.str(HAIR_SLOT).unwrap_or(DEFAULT_HAIR_SLOT);
        descriptor.parts.remove(hair);
    }
    let animation = AnimationSource::load(&assets.resolver, &assets.profile, &descriptor)?;
    let worn: Vec<(u8, u32)> = model
        .equipment
        .iter()
        .map(|worn| (worn.slot, worn.item))
        .collect();
    let outfit = looks
        .dress(
            &items,
            LookSource::Player {
                race_class_look: Some(look),
                appearance: Appearance {
                    face: model.face,
                    hair: model.hair,
                },
                form: None,
            },
            &worn,
            &descriptor,
            animation.skeleton(),
        )
        .ok_or_else(|| format!("could not dress race {race} class {class}"))?;
    let character = assets.with_texture_quality(assets.texture_groups.characters, |assets| {
        Character::load_outfit(assets, &id, descriptor, animation, outfit)
    })?;
    Ok(Preview::Character(Box::new(character)).into())
}

#[cfg(test)]
mod tests {
    use cs_formats::character::Clip;

    use super::*;

    const SAMPLE: &str = include_str!("../examples/shots.toml");

    // Issue #82: the sample shot file parses: 1920x1080 at 60 fps, a monster on the start stage and a dressed player
    // in a named zone, each with its clip steps and camera.
    #[test]
    fn viewer_shots_sample_file_parses() {
        let file = ShotFile::parse(SAMPLE).unwrap();
        assert_eq!((file.width, file.height, file.fps), (1920, 1080, 60));
        assert_eq!(file.shots.len(), 2);
        let [monster, player] = [&file.shots[0], &file.shots[1]];
        assert!(monster.model.asset.is_some() && monster.stage.zone.is_none());
        assert_eq!(
            monster.clips,
            [
                ClipStep {
                    clip: 0,
                    seconds: Some(2.0),
                    hold: 0.0
                },
                ClipStep {
                    clip: 4,
                    seconds: None,
                    hold: 0.0
                },
                ClipStep {
                    clip: 5,
                    seconds: None,
                    hold: 0.0
                },
                ClipStep {
                    clip: 10,
                    seconds: None,
                    hold: 2.0
                },
            ]
        );
        assert_eq!((player.model.race, player.model.class), (Some(1), Some(1)));
        assert!(!player.model.equipment.is_empty());
        assert!(player.stage.weather && player.camera.orbit > 0.0);
    }

    // Issue #82: a shot file is refused with the shot and the reason when a model, stage, clip or camera value cannot
    // be used.
    #[test]
    fn viewer_shots_refuse_unusable_values() {
        let shot = |body: &str| ShotFile::parse(&format!("[[shot]]\n{body}"));
        assert!(shot("seconds = 1\n[shot.model]\nasset = 'a.cschr'").is_ok());
        assert!(
            shot("seconds = 1\n[shot.model]\nrace = 1\nclass = 2\nequipment = [{ slot = 1, item = 9 }]")
                .is_ok()
        );
        for (body, reason) in [
            ("seconds = 1\n[shot.model]\nrace = 1", "race and class"),
            (
                "seconds = 1\n[shot.model]\nasset = 'a'\nrace = 1\nclass = 1",
                "asset, or race",
            ),
            ("[shot.model]\nasset = 'a'", "needs seconds"),
            ("seconds = 0\n[shot.model]\nasset = 'a'", "seconds"),
            (
                "seconds = 1\nstage = { hour = 25 }\n[shot.model]\nasset = 'a'",
                "hour",
            ),
            (
                "seconds = 1\nstage = { zone = 0 }\n[shot.model]\nasset = 'a'",
                "zone",
            ),
            (
                "clips = [{ clip = 0, hold = -1 }]\n[shot.model]\nasset = 'a'",
                "hold",
            ),
            (
                "seconds = 1\ncamera = { distance = 0 }\n[shot.model]\nasset = 'a'",
                "distance",
            ),
            ("seconds = 1\nzoom = 2\n[shot.model]\nasset = 'a'", "zoom"),
        ] {
            let error = shot(body).unwrap_err();
            assert!(error.contains(reason), "{body}: {error}");
        }
        let defaults = shot("seconds = 1\n[shot.model]\nasset = 'a'").unwrap();
        assert_eq!((defaults.width, defaults.height, defaults.fps), (1920, 1080, 60));
        assert!(ShotFile::parse("fps = 60").is_err());
        assert!(ShotFile::parse("fps = 0\n[[shot]]\nseconds = 1\n[shot.model]\nasset = 'a'").is_err());
    }

    // Issue #82: the clip sequence on the 60 fps grid. A step with seconds loops as authored for that long; one
    // without plays once through at the clip's rate; hold adds frames on its last pose (a looping step pauses for
    // it). The shot runs to the end of the sequence unless it gives its own length.
    #[test]
    fn viewer_shots_plan_clip_steps_on_the_frame_grid() {
        let mut slow = Clip::new("die", 0.0, 15.0);
        slow.rate = 15.0;
        let table = ClipTable::new(vec![
            Clip::new("idle", 0.0, 30.0),
            Clip::new("attack", 30.0, 45.0),
            slow,
        ])
        .unwrap();
        let mut shot = ShotFile::parse(
            "[[shot]]\nclips = [{ clip = 0, seconds = 2 }, { clip = 1 }, { clip = 2, hold = 0.5 }, { clip = 0, seconds = 1, hold = 1 }]\n[shot.model]\nasset = 'a'",
        )
        .unwrap()
        .shots
        .remove(0);
        let (segments, total) = plan(&shot, Some(&table), 60).unwrap();
        assert_eq!(
            segments,
            [
                Segment {
                    clip: 0,
                    once: false,
                    start: 0,
                    play: 120,
                    hold: 0
                },
                Segment {
                    clip: 1,
                    once: true,
                    start: 120,
                    play: 30,
                    hold: 0
                },
                Segment {
                    clip: 2,
                    once: true,
                    start: 150,
                    play: 60,
                    hold: 30
                },
                Segment {
                    clip: 0,
                    once: false,
                    start: 240,
                    play: 60,
                    hold: 60
                },
            ]
        );
        assert_eq!(total, 360);
        let starts: Vec<_> = (0..total)
            .filter(|&frame| !actions_at(&segments, frame, true).is_empty())
            .collect();
        assert_eq!(starts, [0, 120, 150, 240, 300]);
        assert!(matches!(
            actions_at(&segments, 240, false).as_slice(),
            [
                CharacterAction::PlayPause,
                CharacterAction::Loop(LoopMode::Authored),
                CharacterAction::Clip(0)
            ]
        ));
        assert!(matches!(
            actions_at(&segments, 300, true).as_slice(),
            [CharacterAction::PlayPause]
        ));
        assert!(matches!(
            actions_at(&segments, 150, true).as_slice(),
            [CharacterAction::Loop(LoopMode::Once), CharacterAction::Clip(2)]
        ));

        shot.seconds = Some(1.5);
        assert_eq!(plan(&shot, Some(&table), 60).unwrap().1, 90);
        assert!(plan(&shot, None, 60).is_err());
        shot.clips[1].clip = 3;
        assert!(plan(&shot, Some(&table), 60).unwrap_err().contains("clip 3"));
    }

    // Issue #82: the shot camera looks at the model's front from the yaw, orbits by the orbit speed and puts the eye
    // at the given height above the ground.
    #[test]
    fn viewer_shots_camera_orbits_the_framed_model() {
        let input = CameraInput {
            distance: 2.0,
            height: Some(1.5),
            yaw: 0.0,
            orbit: 90.0,
        };
        let target = glam::Vec3::new(10.0, 101.0, 20.0);
        let framing = (target, 100.0, 3.0);
        let start = shot_camera(&Camera::default(), input, framing, 0.0, 0.0);
        let eye = start.eye();
        assert!((eye.distance(target) - 6.0).abs() < 1e-3, "{eye}");
        assert!((eye.y - 101.5).abs() < 1e-3, "{eye}");
        assert!(
            eye.z > target.z && (eye.x - target.x).abs() < 1e-3,
            "in front of a +Z model: {eye}"
        );
        let later = shot_camera(&start, input, framing, 0.0, 1.0).eye();
        assert!(
            later.x > target.x && (later.z - target.z).abs() < 1e-3,
            "a quarter turn on: {later}"
        );
        let still = shot_camera(&start, CameraInput { orbit: 0.0, ..input }, framing, 0.0, 5.0).eye();
        assert!(still.distance(eye) < 1e-3);
    }

    // Issue #82: a shot file renders without a window: one PNG per 1/60 s step of the shot at the file's size, the
    // character standing on the start zone's lit ground; a playing clip changes the picture over time.
    #[cfg(feature = "gpu")]
    #[test]
    fn viewer_shots_write_stage_frames_without_a_window() {
        use std::collections::BTreeMap;

        use cs_pack_core::Limits;
        use cs_platform::config::LoadOptions;

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("content");
        cs_testdata::generate(&folder).unwrap();
        let package = crate::package::open_folder(&folder, Limits::default()).unwrap();
        let config = crate::config::registry()
            .unwrap()
            .load_with_env(LoadOptions::default(), &BTreeMap::new(), &[])
            .unwrap();
        let settings = crate::config::ViewerSettings::from_config(&config)
            .unwrap()
            .render_settings();
        let file = root.path().join("shots.toml");
        fs::write(
            &file,
            "width = 64\nheight = 48\n[[shot]]\nname = 'hero'\nstage = { hour = 13 }\n\
             model = { asset = 'characters/hero/hero.cschr' }\nclips = [{ clip = 0, seconds = 0.25 }, { clip = 1, seconds = 0.1, hold = 0.05 }]\n",
        )
        .unwrap();
        let out = root.path().join("frames");
        let profile = RuntimeProfile::load(&package.resolver, &[]).unwrap();
        run(&file, &out, Arc::clone(&package.resolver), profile, settings).unwrap();
        let mut names: Vec<_> = fs::read_dir(out.join("hero"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names.len(), 24, "15 + 6 + 3 frames: {names:?}");
        assert_eq!(
            (names[0].as_str(), names[23].as_str()),
            ("00000.png", "00023.png")
        );
        let read = |index: usize| {
            let (image, _) =
                cs_engine::capture::images::read_png(&out.join(format!("hero/{index:05}.png"))).unwrap();
            assert_eq!((image.width, image.height), (64, 48));
            image.rgba
        };
        let first = read(0);
        let (pixels, _) = first.as_chunks::<4>();
        assert!(
            pixels.iter().any(|pixel| *pixel != pixels[0]),
            "the first frame is flat"
        );
        assert_ne!(first, read(14), "the shot did not change over its first clip");
    }
}
