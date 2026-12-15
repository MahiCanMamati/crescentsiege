//! A model or character subject's scene, the clip controls of a character subject and the dressed subject's load
//! (ENG-160, ENG-165).
//!
//! The host picks a character's clip by its slot ([`Viewport::select_clip`], [`Viewport::clip_slots`]), or none for
//! the rest pose, and plays, pauses, seeks, sets the speed and the looping of the clip shown, all on the frame thread
//! and cheap enough to call every frame. [`Viewport::clip_status`] reads the clip's length and current time. A
//! dressed subject ([`Subject::Dressed`]) also says what it wears ([`Viewport::dressing`]). A new subject, or the
//! same subject loaded again after a package change, starts from its own clip (a dressing's clip slot, a look's
//! clip), playing at speed 1 with the clip's authored looping.
//!
//! A dressed character whose outfit has effect plugs (FXR-080), weapon glows (FXR-085) or plug effects is drawn with
//! them: they are attached as `cs-client` attaches them, advance in [`Viewport::update`] after the character's pose
//! (ANI-050) and draw with it. Its cloaks simulate (CHR-040) and its weapon trails draw in the outfit's colours
//! (FXR-086) as any character subject's do.
//!
//! [`Viewport::export`] exports a dressed character from the package shown, off the frame thread (ENG-166).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use cs_engine::assets::{Assets, LOAD_TIMEOUT, TextureGroup};
use cs_engine::scene::camera::Camera;
use cs_engine::scene::character::{Character, CharacterAction, LoopMode, PoseRequest};
use cs_engine::scene::{DebugViews, Object, Preview, SceneRenderer, View};
use cs_formats::character::Clip;
use cs_platform::window::PixelSize;
use cs_profile::Profile;
use cs_render::RenderOptions;
use cs_render::passes::PreparedScene;

use super::{
    Loader, Scene, Viewport, ViewportError, capture_of, draw_preview, load_error, render_error, tick_scene,
};
use crate::capture::effects::EffectScene;
use crate::dressing::{self, ClipSlot, Dressed, Dressing, DressingResult};
use crate::export::{ExportJob, ExportPackage, ExportRequest, spawn_export};

/// The slowest speed a host can set (ENG-165).
pub const MIN_SPEED: f32 = 0.1;
/// The fastest speed a host can set (ENG-165).
pub const MAX_SPEED: f32 = 4.0;

/// A model or character subject: the object drawn, and for a character its clip slots, the slot shown and, when it
/// is dressed, what it wears.
pub(super) struct ObjectScene {
    pub object: Object,
    /// The clip slots the character's body has (ENG-165); empty for a model.
    clip_slots: Vec<ClipSlot>,
    /// The clip slot shown; `None` is the rest pose.
    selected: Option<ClipSlot>,
    /// What a dressed character wears and why.
    dressing: Option<DressingResult>,
    /// The scene a dressed character's attached effects (effect plugs, weapon glows) advance and draw in; `None`
    /// when it has none.
    effects: Option<Box<EffectScene>>,
}

impl ObjectScene {
    /// A model, or a character that plays its own clip, with the clip slots of a body without a looks row.
    pub fn new(object: Object, profile: &Profile) -> Self {
        let (clip_slots, selected) = match &object.preview {
            Preview::Character(character) => {
                let slots = dressing::clip_slots(profile, None, character.clips());
                let selected = shown_slot(&slots, character.main(), character.clips().get(character.main()));
                (slots, selected)
            }
            Preview::Geometry(_) => (Vec::new(), None),
        };
        Self {
            object,
            clip_slots,
            selected,
            dressing: None,
            effects: None,
        }
    }

    /// ENG-013's tick of the object (see [`tick_scene`]).
    pub fn tick(
        &mut self,
        assets: &Assets,
        camera: &mut Camera,
        view: (PixelSize, DebugViews),
        dt: Duration,
    ) -> Result<(), ViewportError> {
        let objects = std::slice::from_mut(&mut self.object);
        tick_scene(assets, camera, None, objects, view, dt).map_err(load_error)?;
        // ANI-050: the attached effects advance after the pose, from it (F6.5).
        if let Some(effects) = &mut self.effects {
            effects.effects.set_camera(camera.effect_camera());
            effects
                .advance_attachments(objects, dt.as_secs_f32())
                .map_err(load_error)?;
        }
        Ok(())
    }

    /// The draw of the object (see [`draw_preview`]), with its attached effects when it has them.
    pub fn prepare(
        &mut self,
        renderer: &mut SceneRenderer,
        size: PixelSize,
        assets: &Assets,
        options: RenderOptions,
        (camera, view): (&Camera, &View),
        grid: i32,
    ) -> Result<PreparedScene, ViewportError> {
        let objects = std::slice::from_mut(&mut self.object);
        let Some(effects) = &mut self.effects else {
            return draw_preview(renderer, size, assets, objects, view, grid).map_err(render_error);
        };
        // As `draw_preview`: the tick, not the draw, advances the character.
        for object in &mut *objects {
            if let Preview::Character(character) = &mut object.preview {
                character.hold_preview();
            }
        }
        effects.effects.set_camera(camera.effect_camera());
        effects
            .resize(assets, options, size)
            .and_then(|()| effects.prepare(assets, objects, view))
            .map_err(render_error)
    }

    fn character(&mut self) -> Result<&mut Character, ViewportError> {
        match &mut self.object.preview {
            Preview::Character(character) => Ok(character),
            Preview::Geometry(_) => Err(not_a_character()),
        }
    }
}

/// The slot to report for the clip a character plays: its table name's, else the first naming it.
fn shown_slot(slots: &[ClipSlot], index: usize, clip: Option<&Clip>) -> Option<ClipSlot> {
    clip?;
    slots
        .iter()
        .find(|slot| slot.clip == index && slot.binding.is_none())
        .or_else(|| slots.iter().find(|slot| slot.clip == index))
        .cloned()
}

fn not_a_character() -> ViewportError {
    ViewportError::Unsupported("the subject shown is not a character".to_owned())
}

/// The clip a character subject shows and how it plays (ENG-165).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipStatus {
    /// The clip slot shown; `None` is the rest pose.
    pub slot: Option<String>,
    /// The clip's length in seconds at speed 1 (its frames over its rate); `None` in the rest pose.
    pub length: Option<f32>,
    /// The time into the clip in seconds at speed 1, from 0 to the length; `None` in the rest pose.
    pub time: Option<f32>,
    /// Whether the clip advances in [`Viewport::update`].
    pub playing: bool,
    /// The speed factor, from [`MIN_SPEED`] to [`MAX_SPEED`].
    pub speed: f32,
    /// Whether the clip loops as authored (wrap, or pause and blend back); off, it plays once and holds its end.
    pub looping: bool,
}

/// A clip's length in seconds at speed 1.
fn clip_length(clip: &Clip) -> f32 {
    if clip.rate > 0.0 {
        (clip.end.max(clip.start) - clip.start) / clip.rate
    } else {
        0.0
    }
}

impl Viewport {
    fn object_scene(&mut self) -> Result<(&mut Assets, &mut ObjectScene), ViewportError> {
        let assets = self
            .assets
            .as_mut()
            .ok_or_else(|| self.prepare_error.clone().unwrap_or_else(not_a_character))?;
        match &mut self.scene {
            Scene::Object(scene) if matches!(scene.object.preview, Preview::Character(_)) => {
                Ok((assets, scene))
            }
            _ => Err(not_a_character()),
        }
    }

    fn shown_scene(&self) -> Option<&ObjectScene> {
        match &self.scene {
            Scene::Object(scene) => Some(scene),
            _ => None,
        }
    }

    /// The clip slots the character shown has (ENG-165): see [`dressing::clip_slots`]. A dressed character's are its
    /// looks row's; a look's or a character model's are those of a body without a looks row. Empty for any other
    /// subject.
    pub fn clip_slots(&self) -> &[ClipSlot] {
        self.shown_scene().map_or(&[], |scene| &scene.clip_slots)
    }

    /// Shows the clip slot `slot` ([`ClipSlot::name`]) from its start, or with `None` the rest pose, on the character
    /// shown (ENG-165). The next draw shows it. The clip blends in from the one before as `cs-client` starts a clip,
    /// at once while paused. Playing, speed and looping stay as they were.
    ///
    /// # Errors
    /// [`ViewportError::Missing`] for a slot the body does not have; [`ViewportError::Unsupported`] when the subject
    /// shown is not a character.
    pub fn select_clip(&mut self, slot: Option<&str>) -> Result<(), ViewportError> {
        let (assets, scene) = self.object_scene()?;
        let Some(name) = slot else {
            scene.object.pose = Some(PoseRequest::Rest);
            scene.selected = None;
            return Ok(());
        };
        let slot = scene
            .clip_slots
            .iter()
            .find(|slot| slot.name == name)
            .cloned()
            .ok_or_else(|| ViewportError::Missing(format!("the character has no clip slot {name}")))?;
        scene
            .character()?
            .apply(assets, CharacterAction::Clip(slot.clip))
            .map_err(load_error)?;
        scene.object.pose = None;
        scene.selected = Some(slot);
        Ok(())
    }

    /// Plays (`true`) or pauses the clip of the character shown (ENG-165). A paused clip does not advance in
    /// [`Self::update`].
    ///
    /// # Errors
    /// [`ViewportError::Unsupported`] when the subject shown is not a character.
    pub fn set_playing(&mut self, playing: bool) -> Result<(), ViewportError> {
        let (assets, scene) = self.object_scene()?;
        let character = scene.character()?;
        if character.playing() != playing {
            character
                .apply(assets, CharacterAction::PlayPause)
                .map_err(load_error)?;
        }
        Ok(())
    }

    /// Moves the clip of the character shown to `seconds` into it at speed 1 (ENG-165), clamped to 0 and the clip's
    /// length, and poses it there at once: the next draw shows that pose, which is the pose `cs-client`'s animation
    /// has that long after it started the clip. A playing clip plays on from there; a paused one stays there.
    ///
    /// # Errors
    /// [`ViewportError::Unsupported`] when the subject shown is not a character, shows its rest pose, or `seconds`
    /// is not finite.
    pub fn seek(&mut self, seconds: f32) -> Result<(), ViewportError> {
        if !seconds.is_finite() {
            return Err(ViewportError::Unsupported(format!(
                "a clip cannot seek to {seconds} seconds"
            )));
        }
        let (assets, scene) = self.object_scene()?;
        if scene.selected.is_none() {
            return Err(ViewportError::Unsupported(
                "the character shows its rest pose: select a clip to seek in".to_owned(),
            ));
        }
        let character = scene.character()?;
        let clip = character
            .clips()
            .get(character.main())
            .ok_or_else(|| ViewportError::Load("the clip shown is not in the clip table".to_owned()))?;
        let time = seconds.clamp(0.0, clip_length(clip));
        let frame = (clip.start + time * clip.rate).min(clip.end.max(clip.start));
        let playing = character.playing();
        // Scrubbing pauses: a playing clip plays on from the frame it scrubbed to.
        character
            .apply(assets, CharacterAction::Scrub(frame))
            .map_err(load_error)?;
        if playing {
            character
                .apply(assets, CharacterAction::PlayPause)
                .map_err(load_error)?;
        }
        // Pose at once: the draw only draws the pose the last update left.
        let speed = character.speed();
        character.advance_locomotion(0.0, speed).map_err(load_error)
    }

    /// Sets the speed factor of the character shown's clip (ENG-165) and returns the speed set: `speed` clamped to
    /// [`MIN_SPEED`] and [`MAX_SPEED`] (the profile's animation speed limits may narrow it further as the clip
    /// plays).
    ///
    /// # Errors
    /// [`ViewportError::Unsupported`] when the subject shown is not a character or `speed` is not finite.
    pub fn set_speed(&mut self, speed: f32) -> Result<f32, ViewportError> {
        if !speed.is_finite() {
            return Err(ViewportError::Unsupported(format!(
                "a clip cannot play at speed {speed}"
            )));
        }
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let (assets, scene) = self.object_scene()?;
        scene
            .character()?
            .apply(assets, CharacterAction::Speed(speed))
            .map_err(load_error)?;
        Ok(speed)
    }

    /// Loops the clip of the character shown as authored (`true`), or plays it once and holds its end (ENG-165). It
    /// goes on from the frame it is at.
    ///
    /// # Errors
    /// [`ViewportError::Unsupported`] when the subject shown is not a character.
    pub fn set_looping(&mut self, looping: bool) -> Result<(), ViewportError> {
        let mode = if looping {
            LoopMode::Authored
        } else {
            LoopMode::Once
        };
        let (assets, scene) = self.object_scene()?;
        scene
            .character()?
            .apply(assets, CharacterAction::Loop(mode))
            .map_err(load_error)
    }

    /// The clip the character shown plays and how (ENG-165); `None` when the subject shown is not a character.
    pub fn clip_status(&self) -> Option<ClipStatus> {
        let scene = self.shown_scene()?;
        let Preview::Character(character) = &scene.object.preview else {
            return None;
        };
        let clip = scene
            .selected
            .as_ref()
            .and_then(|_| character.clips().get(character.main()));
        let time = clip.map(|clip| {
            let frame = character.frame();
            if clip.rate > 0.0 {
                ((frame - clip.start) / clip.rate).clamp(0.0, clip_length(clip))
            } else {
                0.0
            }
        });
        Some(ClipStatus {
            slot: scene.selected.as_ref().map(|slot| slot.name.clone()),
            length: clip.map(clip_length),
            time,
            playing: character.playing(),
            speed: character.speed(),
            looping: character.loop_mode() == LoopMode::Authored,
        })
    }

    /// What the dressed character shown wears and why (ENG-165): its parts, plugs, effect plugs and hand visuals
    /// with their asset IDs and origins, and the slots left empty with the reason. `None` for any other subject.
    pub fn dressing(&self) -> Option<&DressingResult> {
        self.shown_scene()?.dressing.as_ref()
    }
}

impl Loader<'_> {
    /// Loads a dressed character (ENG-165) with the shared dresser ([`dressing::dress`]): its character first, then
    /// each part and plug it wears, then their textures.
    pub(super) fn load_dressed(&mut self, dressing: &Dressing) -> Result<ObjectScene, ViewportError> {
        let tables = self
            .dressing
            .map_err(|reason| ViewportError::Missing(reason.to_owned()))?;
        let Dressed {
            character: id,
            descriptor,
            animation,
            outfit,
            result,
            clip_slots,
        } = dressing::dress(&self.assets.resolver, &self.assets.profile, tables, dressing)?;
        self.report(&id);
        for asset in result
            .parts
            .iter()
            .map(|part| &part.asset)
            .chain(result.plugs.iter().map(|plug| &plug.asset))
        {
            self.report(asset);
        }
        let selected = match &dressing.clip {
            Some(name) => Some(
                clip_slots
                    .iter()
                    .find(|slot| slot.name == *name)
                    .cloned()
                    .ok_or_else(|| ViewportError::Load(format!("{id} has no clip slot {name}")))?,
            ),
            None => None,
        };
        // The character's own pieces and the outfit's are assembled together.
        self.report(&id);
        let character = self
            .assets
            .with_texture_group(Some(TextureGroup::Characters), |assets| {
                let mut character = Character::load_outfit(assets, &id, descriptor, animation, outfit)?;
                if let Some(slot) = &selected {
                    character.apply(assets, CharacterAction::Clip(slot.clip))?;
                }
                assets.textures.finish_pending(LOAD_TIMEOUT)?;
                character.check()?;
                Ok(character)
            })
            .map_err(load_error)?;
        let attached = character.has_equipped_effects();
        let mut object = Object::from(Preview::Character(Box::new(character)));
        if selected.is_none() {
            object.pose = Some(PoseRequest::Rest);
        }
        // The effect plugs and weapon glows `cs-client` attaches to the character (FXR-080, FXR-085).
        let effects = if attached {
            let settings = crate::capture::settings::Settings::from_values(
                self.settings.clone(),
                &BTreeMap::new(),
                false,
            )
            .map_err(load_error)?;
            let scene = EffectScene::new(
                &capture_of(Vec::new())?,
                self.assets,
                std::slice::from_mut(&mut object),
                true,
                &settings,
                self.resolution,
                self.camera.effect_camera(),
            )
            .map_err(load_error)?;
            Some(Box::new(scene))
        } else {
            None
        };
        Ok(ObjectScene {
            object,
            clip_slots,
            selected,
            dressing: Some(result),
            effects,
        })
    }
}

impl Viewport {
    /// Starts exporting `request` from the package this viewport shows (ENG-166), with its runtime profile and its
    /// opened looks and item tables, on a new thread: see [`crate::export`].
    ///
    /// # Errors
    /// The preparation's error, or [`ViewportError::Missing`], before the package is prepared;
    /// [`ViewportError::Unsupported`] when the export's thread cannot start.
    pub fn export(&self, request: ExportRequest) -> Result<ExportJob, ViewportError> {
        let assets = self.assets.as_ref().ok_or_else(|| {
            self.prepare_error
                .clone()
                .unwrap_or_else(|| ViewportError::Missing("the package is not prepared yet".to_owned()))
        })?;
        let package = ExportPackage {
            resolver: Arc::clone(&assets.resolver),
            profile: Arc::new(assets.profile.clone()),
            tables: self.dressing.as_ref().ok().cloned(),
        };
        spawn_export(package, request).map_err(|error| ViewportError::Unsupported(error.to_string()))
    }
}
