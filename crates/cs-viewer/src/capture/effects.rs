use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use cs_engine::assets::{Assets, LOAD_TIMEOUT, Result, Textures};
use cs_engine::capture::model::{
    self as model, Capture, DEFAULT_SEQUENCE_STEP, MAX_TICKS, Omit, sequence_tick_at,
};
use cs_engine::scene::camera::Aabb;
use cs_engine::scene::{LineDrawer, Lines, Object, ObjectDraws, Preview, View, WorldEffects};
use cs_formats::effect::{self, Effect, PartKind};
use cs_formats::mesh::{Bounds, TextureSource};
use cs_formats::shape::ShapeAsset;
use cs_pack_core::AssetKind;
use cs_platform::window::PixelSize;
use cs_render::character::CharacterDrawer;
use cs_render::effects::mesh::{EffectMeshAsset, EffectMeshInstance};
use cs_render::effects::{EffectDraw, EmptyFrame};
use cs_render::material::{Material, MaterialTexture};
use cs_render::mesh::MeshProfileSettings;
use cs_render::passes::{ClassicRenderer, ClassicTarget, PassSettings, ScenePass};
use cs_render::shading::{Camera, Scene};
use cs_render::world::objects::ShapeResources;
use cs_render::{OffscreenTarget, RgbaImage};
use cs_world::effects::billboard::BillboardTuning;
use cs_world::effects::instance::{EffectRuntime, Instance, InstanceLife};
use cs_world::effects::mesh_part::{MeshShape, MeshTuning};
use cs_world::effects::part::{EffectFrame, PartFactories};
use cs_world::effects::particle::{self, EmitterShape, ParticleTuning};
use cs_world::effects::{EffectCamera, EffectDetail, EffectSettings, FlatGround, Primitive};
use glam::{Mat3, Mat4, Vec3};

use super::settings::Settings;
use crate::viewport::NothingDrawn;

// Each capture starts its own instance serials and random streams.
pub(super) const SEED: u64 = 1;

pub(super) const CAPTURE_GROUND: FlatGround = FlatGround {
    height: 0.0,
    lift: 0.0,
};

pub(super) fn camera(input: &model::Camera, render: Camera) -> EffectCamera {
    let look_at = Vec3::from(input.look_at);
    EffectCamera {
        eye: render.eye,
        look_at,
        direction: (look_at - render.eye).normalize_or_zero(),
        rotation: Mat3::from_mat4(render.view).transpose(),
        near: input.near,
        vertical_fov: input.vertical_fov_deg.to_radians(),
        far: render.far,
        aspect: Some(render.projection.y_axis.y / render.projection.x_axis.x),
    }
}

pub(crate) struct Effects {
    instances: Vec<Scheduled>,
    /// The runtime that made the instances, which makes their twins for [`Self::loop_draws`].
    runtime: EffectRuntime<()>,
    /// Each mesh part shape's parts' mesh bounds, by shape ID and part index, for [`Self::loop_draws`].
    part_bounds: BTreeMap<String, Vec<Option<Bounds>>>,
    tick: Option<u32>,
    step: f64,
    /// Time [`Self::advance_looping`] has not stepped yet, under one step.
    unstepped: f64,
    camera: EffectCamera,
    detail: EffectDetail,
    textures: BTreeMap<String, Textures>,
    shapes: BTreeMap<String, ShapeResources>,
}

struct Scheduled {
    start_tick: u32,
    bundle: Arc<Effect>,
    instance: Instance,
}

/// The time an effect that never ends by itself is sampled over for [`Effects::loop_draws`] (ENG-160): a part with
/// life 0 stays live until it is stopped (FXR-021), and so does a bundle of such parts with life 0 (FXR-013).
pub(crate) const UNENDING_SAMPLE_SECONDS: f64 = 2.0;

/// The most steps [`Effects::loop_draws`] samples one loop in; a longer loop is sampled in this many wider steps.
pub(crate) const MAX_LOOP_SAMPLES: u32 = 600;

/// What one loop of the effects draws (ENG-160).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum LoopDraws {
    /// The world box around everything drawn during the loop.
    Drawn(Aabb),
    /// Nothing is drawn during the loop, and why.
    Nothing(NothingDrawn),
}

/// The length of one loop of `effect` in seconds, as [`Effects::loop_draws`] samples it: the bundle's life when it
/// has one (FXR-013); otherwise the latest end of its parts, each at its `start_time + fade_in + life + fade_out`
/// (a particle part's particles may live `life_max` longer, FXR-021) or, for a part with life 0, which stays live
/// until stopped, at its `start_time + fade_in` plus [`UNENDING_SAMPLE_SECONDS`]. With no parts it is 0.
pub(crate) fn loop_seconds(effect: &Effect) -> f64 {
    if effect.life > 0.0 && effect.life.is_finite() {
        return f64::from(effect.life);
    }
    effect
        .parts
        .iter()
        .map(|part| {
            let common = &part.common;
            let start = f64::from(common.start_time) + f64::from(common.fade_in);
            let end = if common.life > 0.0 {
                start + f64::from(common.life) + f64::from(common.fade_out)
            } else {
                start + UNENDING_SAMPLE_SECONDS
            };
            match &part.kind {
                PartKind::Particle(particle) => end + f64::from(particle.life_max.max(0.0)),
                _ => end,
            }
        })
        .filter(|end| end.is_finite())
        .fold(0.0, f64::max)
}

impl Effects {
    fn load(
        capture: &Capture,
        assets: &mut Assets,
        camera: EffectCamera,
        detail: EffectDetail,
        particle_thinning: bool,
    ) -> Result<Self> {
        let mut bundles = BTreeMap::<&str, Arc<Effect>>::new();
        let mut frames = BTreeSet::new();
        let mut shapes = BTreeMap::new();
        let mut mesh_parts = BTreeMap::new();
        let mut part_bounds = BTreeMap::new();
        let mut emitters = BTreeMap::new();
        for object in capture
            .scene
            .objects
            .iter()
            .filter(|object| object.trigger.is_some())
        {
            if bundles.contains_key(object.asset.as_str()) {
                continue;
            }
            let bundle = effect::read(&assets.read(&object.asset, AssetKind::Effect)?)?;
            for part in &bundle.parts {
                frames.extend(part.common.frames.iter().flatten().cloned());
                match &part.kind {
                    PartKind::Mesh(mesh) if !shapes.contains_key(&mesh.shape) => {
                        let id = &mesh.shape;
                        let shape = ShapeAsset::from_slice(&assets.read(id, AssetKind::Mesh)?)?;
                        for material in shape.mesh_asset().materials() {
                            match &material.texture {
                                TextureSource::None => {}
                                TextureSource::Single(id) => {
                                    frames.insert(id.clone());
                                }
                                TextureSource::Frames { frames: ids, .. } => {
                                    frames.extend(ids.iter().flatten().cloned());
                                }
                            }
                        }
                        mesh_parts.insert(id.clone(), Arc::new(MeshShape::new(&shape)));
                        part_bounds.insert(id.clone(), shape_part_bounds(&shape));
                        let mesh = assets.mesh(id.parse()?)?;
                        shapes.insert(
                            id.clone(),
                            ShapeResources::new(shape, mesh, &mut assets.textures)?,
                        );
                    }
                    PartKind::Particle(particle) => {
                        if let Some(id) = &particle.emitter_shape
                            && !emitters.contains_key(id)
                        {
                            let shape = ShapeAsset::from_slice(&assets.read(id, AssetKind::Mesh)?)?;
                            emitters.insert(id.clone(), Arc::new(EmitterShape::new(Arc::new(shape))));
                        }
                    }
                    _ => {}
                }
            }
            bundles.insert(&object.asset, Arc::new(bundle));
        }
        let textures = frames
            .into_iter()
            .map(|id| {
                let mut material = Material::default();
                material.texture = TextureSource::Single(id.clone());
                Ok((id, Textures::load(&material, assets)?))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        assets.textures.finish_pending(LOAD_TIMEOUT)?;
        for texture in textures.values() {
            texture.check()?;
        }
        let profile = &assets.profile.profile;
        let factories = PartFactories {
            particle: particle::factory(
                thinning(ParticleTuning::from_profile(profile)?, particle_thinning),
                move |id| emitters.get(id).cloned(),
            ),
            billboard: BillboardTuning::from_profile(profile).factory(),
            mesh_part: MeshTuning::from_profile(profile).factory(move |id| mesh_parts.get(id).cloned()),
        };
        let mut runtime = EffectRuntime::<()>::from_profile(SEED, profile)?.with_factories(factories);
        let step = capture
            .sequence
            .as_ref()
            .map_or(DEFAULT_SEQUENCE_STEP, |sequence| sequence.step);
        let mut instances = Vec::new();
        for object in &capture.scene.objects {
            let Some(trigger) = object.trigger else { continue };
            let bundle = bundles
                .get(object.asset.as_str())
                .ok_or("missing loaded effect bundle")?;
            let mut instance = runtime.create_persistent(Arc::clone(bundle))?;
            instance.placement.position = object.position.into();
            instance
                .placement
                .set_direction(Mat3::from_rotation_y(object.heading) * instance.placement.forward());
            if let Some(scale) = object.scale {
                let [x, y, z] = scale.axes();
                if x != y || x != z {
                    return Err("effect scale must be uniform".into());
                }
                instance.placement.plug_scale = x;
                instance.placement.target_scale = x;
            }
            instances.push(Scheduled {
                start_tick: trigger_tick(trigger, step)?,
                bundle: Arc::clone(bundle),
                instance,
            });
        }
        Ok(Self {
            instances,
            runtime,
            part_bounds,
            tick: None,
            step,
            unstepped: 0.0,
            camera,
            detail,
            textures,
            shapes,
        })
    }

    pub(super) fn seek(&mut self, seconds: f64) -> Result<()> {
        let target = sequence_tick_at(seconds, self.step)?;
        let frame = EffectFrame {
            camera: &self.camera,
            ground: &CAPTURE_GROUND,
            detail: self.detail,
        };
        for tick in self.tick.map_or(0, |tick| tick + 1)..=target {
            for Scheduled {
                start_tick, instance, ..
            } in &mut self.instances
            {
                match tick.cmp(start_tick) {
                    std::cmp::Ordering::Less => {}
                    std::cmp::Ordering::Equal => instance.start(),
                    std::cmp::Ordering::Greater => instance.update(self.step as f32, frame, 0.0),
                }
            }
        }
        self.tick = Some(target);
        Ok(())
    }

    /// The camera the effects face and are culled against from the next step or draw on.
    pub(crate) fn set_camera(&mut self, camera: EffectCamera) {
        self.camera = camera;
    }

    /// Advances every effect by `dt` in the sequence's fixed steps, starting each one again on the step after it
    /// ends, so it plays in a loop (ENG-160). Time under one step is carried to the next call.
    pub(crate) fn advance_looping(&mut self, dt: f64) {
        let frame = EffectFrame {
            camera: &self.camera,
            ground: &CAPTURE_GROUND,
            detail: self.detail,
        };
        if self.step <= 0.0 {
            return;
        }
        self.unstepped += dt.max(0.0);
        while self.unstepped >= self.step {
            self.unstepped -= self.step;
            for Scheduled { instance, .. } in &mut self.instances {
                if instance.life() == InstanceLife::Dead {
                    instance.start();
                } else {
                    instance.update(self.step as f32, frame, 0.0);
                }
            }
        }
    }

    /// The effects' clocks, in seconds since each last started.
    #[cfg(all(test, feature = "gpu"))]
    pub(crate) fn clocks(&self) -> Vec<f32> {
        self.instances
            .iter()
            .map(|scheduled| scheduled.instance.clock())
            .collect()
    }

    /// What one loop of each effect draws, as the viewport plays it (ENG-160): a twin of each instance (made by the
    /// same runtime with the same serial, so the same random stream, and given the same placement) is started and
    /// stepped through one loop ([`loop_seconds`]) at the fixed step, as [`Self::advance_looping`] steps it, until it
    /// ends; a loop longer than [`MAX_LOOP_SAMPLES`] steps is sampled in that many wider steps. Each step's draws are
    /// unioned in world space: a mesh part's mesh bounds through its placed matrix (offset, scale and growth included),
    /// a particle or billboard quad as the box around the sphere it turns in (so it holds for any camera), a ground
    /// fan's and a line trail's own vertices. Only what is drawn counts ([`drawn_box`]); a draw that shows nothing is
    /// left out: every vertex at alpha 0 (a fade below 1/255 is already 0, FXR-005), no area to raster (a particle
    /// shrunk to size 0, which the runtime keeps flying, FXR-035; a billboard or ground fan of size 0; a mesh part
    /// placed flat on two axes; a line trail whose ends meet), a one-sided quad facing away from the camera (as the
    /// renderer culls it), an empty frame the profile skips (`empty_frame`, FXR-071), or a particle when particles are
    /// omitted. The twins see an unbounded view, so no mesh part is culled. The instances shown are not touched.
    ///
    /// With nothing drawn the reason is, in this order: no parts; no part starting within the loop; every draw that
    /// would show skipped for its empty frame; otherwise nothing visible (transparent, hidden, of no area or nothing
    /// emitted).
    pub(crate) fn loop_draws(&mut self, empty_frame: EmptyFrame, omit_particles: bool) -> Result<LoopDraws> {
        let camera = EffectCamera {
            aspect: None,
            ..self.camera
        };
        let frame = EffectFrame {
            camera: &camera,
            ground: &CAPTURE_GROUND,
            detail: self.detail,
        };
        let fixed = if self.step > 0.0 {
            self.step
        } else {
            DEFAULT_SEQUENCE_STEP
        };
        let mut bounds: Option<Aabb> = None;
        let mut any_part = false;
        let mut any_start = false;
        // Whether every draw that would show was skipped for its empty frame (and there was one).
        let mut only_empty_frames: Option<bool> = None;
        let mut primitives = Vec::new();
        for scheduled in &self.instances {
            let seconds = loop_seconds(&scheduled.bundle);
            any_part |= !scheduled.bundle.parts.is_empty();
            any_start |= scheduled
                .bundle
                .parts
                .iter()
                .any(|part| f64::from(part.common.start_time) <= seconds);
            let needed = (seconds / fixed).ceil() + 1.0;
            let (steps, step) = if needed > f64::from(MAX_LOOP_SAMPLES) {
                (MAX_LOOP_SAMPLES, seconds / f64::from(MAX_LOOP_SAMPLES))
            } else {
                (needed as u32, fixed)
            };
            let mut twin = self
                .runtime
                .create_persistent_as(scheduled.instance.serial(), Arc::clone(&scheduled.bundle))?;
            twin.placement = scheduled.instance.placement;
            twin.start();
            for _ in 0..steps {
                twin.update(step as f32, frame, 0.0);
                if twin.life() == InstanceLife::Dead {
                    break;
                }
                primitives.clear();
                twin.draw(frame, &mut primitives);
                for primitive in &primitives {
                    if omit_particles && primitive.is_particle() {
                        continue;
                    }
                    match drawn_box(primitive, empty_frame, &self.part_bounds, camera.eye) {
                        Ok((min, max)) => {
                            bounds = Some(bounds.map_or(Aabb::new(min, max), |bounds| {
                                Aabb::new(bounds.min.min(min), bounds.max.max(max))
                            }));
                        }
                        Err(Unseen::EmptyFrame) => {
                            only_empty_frames.get_or_insert(true);
                        }
                        Err(Unseen::Other) => only_empty_frames = Some(false),
                    }
                }
            }
        }
        Ok(match bounds {
            Some(bounds) => LoopDraws::Drawn(bounds),
            None if !any_part => LoopDraws::Nothing(NothingDrawn::NoParts),
            None if !any_start => LoopDraws::Nothing(NothingDrawn::NoPartStarts),
            None if only_empty_frames == Some(true) => LoopDraws::Nothing(NothingDrawn::EmptyFrames),
            None => LoopDraws::Nothing(NothingDrawn::NothingVisible),
        })
    }

    pub(crate) fn primitives(&self) -> Vec<Primitive> {
        let frame = EffectFrame {
            camera: &self.camera,
            ground: &CAPTURE_GROUND,
            detail: self.detail,
        };
        let mut primitives = Vec::new();
        for scheduled in &self.instances {
            scheduled.instance.draw(frame, &mut primitives);
        }
        primitives
    }
}

/// `tuning`, with distance thinning off unless `on`.
fn thinning(tuning: ParticleTuning, on: bool) -> ParticleTuning {
    if on { tuning } else { tuning.without_thinning() }
}

/// Each part's mesh bounds of a shape, by the part index a mesh part's draw names, as the renderer finds its geometry.
fn shape_part_bounds(shape: &ShapeAsset) -> Vec<Option<Bounds>> {
    let meshes = shape.mesh_asset().meshes();
    shape
        .parts()
        .iter()
        .map(|part| meshes.get(part.mesh).map(|mesh| mesh.bounds))
        .collect()
}

/// Whether a draw with `surface`'s frame shows at all: a texture, or an empty frame the profile draws untextured
/// (except an unblended particle, which it still skips; FXR-071).
fn frame_draws(
    surface: &cs_world::effects::EffectSurface,
    is_particle: bool,
    empty_frame: EmptyFrame,
) -> bool {
    surface.texture.is_some()
        || (empty_frame == EmptyFrame::Untextured && !(is_particle && surface.state & 1 == 0))
}

/// Why a draw shows nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unseen {
    /// Its frame is empty and the profile skips it (FXR-071).
    EmptyFrame,
    /// It rasters nothing whatever its frame (transparent, of no area or culled), or has no geometry to place.
    Other,
}

/// The world box a draw covers, or why it shows nothing (see [`Effects::loop_draws`]). A draw counts only when it
/// rasters something seen from `eye` (the camera the twins draw for):
/// - some vertex alpha above 0 (the renderer's least visible alpha is one step, 1/255; a fade below that is already
///   0 in the vertex byte, FXR-005);
/// - a triangle of non-zero area: a quad's two (FXR-008), a ground fan's eight around its centre, a mesh part's
///   placed shape-part bounds that are not a point or a line (one zero axis leaves a flat shape that still draws), a
///   line trail's two distinct ends;
/// - for a one-sided particle or billboard quad (state bit 1 clear), a triangle facing `eye`, as the renderer culls
///   back faces (counter-clockwise is the front, FXR-008). These quads turn with the camera (FXR-035, FXR-042), so
///   the face they show does not change as it moves; a quad mirrored on one axis by a negative size shows its back.
///   Ground fans and mesh parts keep their facing in the world and count from either side.
///
/// A draw that rasters nothing is [`Unseen::Other`] whatever its frame.
fn drawn_box(
    primitive: &Primitive,
    empty_frame: EmptyFrame,
    part_bounds: &BTreeMap<String, Vec<Option<Bounds>>>,
    eye: Vec3,
) -> std::result::Result<(Vec3, Vec3), Unseen> {
    let shown = |rasters: bool, surface, is_particle| {
        if !rasters {
            Err(Unseen::Other)
        } else if frame_draws(surface, is_particle, empty_frame) {
            Ok(())
        } else {
            Err(Unseen::EmptyFrame)
        }
    };
    let (min, max) = match primitive {
        Primitive::Quad {
            vertices,
            surface,
            is_particle,
        } => {
            let corners = vertices.map(|v| v.position);
            let [c0, c1, c2, c3] = corners;
            let two_sided = surface.state & 2 != 0;
            // The triangles the renderer draws, (c0, c2, c1) and (c0, c3, c2) (FXR-008).
            let rasters = [[c0, c2, c1], [c0, c3, c2]].iter().any(|&[a, b, c]| {
                let normal = (b - a).cross(c - a);
                normal != Vec3::ZERO && (two_sided || (eye - a).dot(normal) > 0.0)
            });
            shown(
                rasters && vertices.iter().any(|v| v.colour[3] != 0),
                surface,
                *is_particle,
            )?;
            let centre = corners.iter().sum::<Vec3>() / 4.0;
            let radius = corners
                .iter()
                .map(|corner| corner.distance(centre))
                .fold(0.0, f32::max);
            (centre - Vec3::splat(radius), centre + Vec3::splat(radius))
        }
        Primitive::GroundFan { vertices, surface } => {
            let [centre, ring @ ..] = vertices.map(|v| v.position);
            let rasters = ring
                .iter()
                .zip(ring.iter().skip(1))
                .any(|(a, b)| (*a - centre).cross(*b - centre) != Vec3::ZERO);
            shown(
                rasters && vertices.iter().any(|v| v.colour[3] != 0),
                surface,
                false,
            )?;
            points_box(vertices.iter().map(|v| v.position)).ok_or(Unseen::Other)?
        }
        Primitive::MeshPart {
            shape,
            part,
            world_from_mesh,
            alpha,
            surface,
            ..
        } => {
            let bounds = part_bounds
                .get(shape.as_ref())
                .and_then(|parts| parts.get(*part).copied().flatten());
            let rasters = bounds.is_some_and(|bounds| placed_box_has_area(*world_from_mesh, bounds));
            shown(rasters && *alpha != 0, surface, false)?;
            bounds
                .and_then(|bounds| transformed_box(*world_from_mesh, bounds))
                .ok_or(Unseen::Other)?
        }
        // A weapon's glow, never a bundle's part.
        Primitive::GlowLayer { .. } => return Err(Unseen::Other),
        Primitive::LineTrail { vertices } => {
            let [head, tail] = vertices;
            if head.position == tail.position || vertices.iter().all(|v| v.colour[3] == 0) {
                return Err(Unseen::Other);
            }
            points_box(vertices.iter().map(|v| v.position)).ok_or(Unseen::Other)?
        }
    };
    if min.is_finite() && max.is_finite() {
        Ok((min, max))
    } else {
        Err(Unseen::Other)
    }
}

/// Whether a mesh's `bounds` placed by `world_from_mesh` span an area: two of the placed box's edges are not
/// parallel. A box placed as a point or a line holds only triangles of no area; empty bounds (min above max) hold
/// none.
fn placed_box_has_area(world_from_mesh: Mat4, bounds: Bounds) -> bool {
    let extent = Vec3::from(bounds.max) - Vec3::from(bounds.min);
    if !extent.cmpge(Vec3::ZERO).all() {
        return false;
    }
    let linear = Mat3::from_mat4(world_from_mesh);
    let [x, y, z] = [
        linear.x_axis * extent.x,
        linear.y_axis * extent.y,
        linear.z_axis * extent.z,
    ];
    [x.cross(y), y.cross(z), z.cross(x)]
        .iter()
        .any(|normal| *normal != Vec3::ZERO)
}

fn points_box(points: impl Iterator<Item = Vec3>) -> Option<(Vec3, Vec3)> {
    points.fold(None, |bounds, point| {
        Some(bounds.map_or((point, point), |(min, max): (Vec3, Vec3)| {
            (min.min(point), max.max(point))
        }))
    })
}

/// The world box around a mesh's bounds placed by `world_from_mesh`: the box of its eight transformed corners.
fn transformed_box(world_from_mesh: Mat4, bounds: Bounds) -> Option<(Vec3, Vec3)> {
    let [min, max] = [Vec3::from(bounds.min), Vec3::from(bounds.max)];
    points_box((0..8).map(|corner| {
        let pick = |bit: u32, axis: usize| {
            if corner & (1 << bit) == 0 {
                min[axis]
            } else {
                max[axis]
            }
        };
        world_from_mesh.transform_point3(Vec3::new(pick(0, 0), pick(1, 1), pick(2, 2)))
    }))
}

fn trigger_tick(trigger: f64, step: f64) -> Result<u32> {
    let nearest = sequence_tick_at(trigger, step)?;
    let boundary = f64::from(nearest) * step;
    let tick = nearest + u32::from(trigger > boundary + super::timing::time_rounding(boundary, trigger));
    if tick > MAX_TICKS {
        return Err("effect trigger exceeds the sequence update limit".into());
    }
    Ok(tick)
}

/// Compose explicit effect objects with the normal preview object draws in the classic passes.
pub(crate) struct EffectScene {
    pub effects: Effects,
    target: ClassicTarget,
    output: OffscreenTarget,
    classic: ClassicRenderer,
    characters: CharacterDrawer,
    lines: LineDrawer,
    size: PixelSize,
    meshes: Vec<EffectMeshInstance>,
    passes: PassSettings,
    attached: Option<WorldEffects>,
    omit_particles: bool,
    /// The profile's draw of an empty frame (FXR-071), for [`Self::loop_draws`].
    empty_frame: EmptyFrame,
}

impl EffectScene {
    pub(crate) fn new(
        capture: &Capture,
        assets: &mut Assets,
        objects: &mut [Object],
        equipped_effects: bool,
        settings: &Settings,
        size: PixelSize,
        camera: EffectCamera,
    ) -> Result<Self> {
        let effects = Effects::load(
            capture,
            assets,
            camera,
            settings.effect_detail,
            settings.particle_thinning,
        )?;
        let attached = if equipped_effects {
            let mut effects = WorldEffects::load(assets, BTreeMap::new(), SEED, objects, false)?;
            effects.settings.weapon_effects = settings.weapon_effects;
            effects.settings.detail = settings.effect_detail;
            for object in objects {
                if let Preview::Character(character) = &mut object.preview
                    && character.outfit_effects().is_some()
                {
                    character.attach_world_effect(&mut effects)?;
                }
            }
            Some(effects)
        } else {
            None
        };
        let profile = &assets.profile.profile;
        let mut effect_settings = EffectSettings::for_profile(profile);
        if let Some(limit) = settings.effect_primitive_limit {
            effect_settings.primitive_limit = limit;
        }
        let options = settings.render.render_options(assets.profile.render);
        let gpu = &assets.gpu;
        let classic = ClassicRenderer::with_vertex_layout(gpu, options, CharacterDrawer::VERTEX_LAYOUT)?;
        Ok(Self {
            effects,
            target: classic.create_target(size)?,
            classic,
            output: OffscreenTarget::with_device(gpu, size, options)?,
            characters: CharacterDrawer::new(gpu)?,
            lines: LineDrawer::new(gpu, options),
            size,
            meshes: Vec::new(),
            passes: PassSettings::from_profile_with_effects(profile, effect_settings)?,
            attached,
            omit_particles: capture.omit.contains(&Omit::EffectParticles),
            empty_frame: EmptyFrame::from_profile(profile),
        })
    }

    /// What one loop of the scene's effects draws ([`Effects::loop_draws`]), with the profile's empty frame rule and
    /// the capture's particle omission. CPU work only; the viewport runs it on its loader thread.
    pub(crate) fn loop_draws(&mut self) -> Result<LoopDraws> {
        self.effects.loop_draws(self.empty_frame, self.omit_particles)
    }

    pub(super) fn step_attachments(&mut self, objects: &mut [Object]) -> Result<()> {
        let step = self.effects.step as f32;
        self.advance_attachments(objects, step)
    }

    /// Advances the characters' attached effect plugs and weapon glows by `seconds`, each at the pose its character
    /// shows now: the capture's fixed step, or the frame time of a host that ticks its own frames (the viewport's
    /// dressed character, ENG-165).
    pub(crate) fn advance_attachments(&mut self, objects: &mut [Object], seconds: f32) -> Result<()> {
        let Some(effects) = &mut self.attached else {
            return Ok(());
        };
        let settings = effects.settings;
        let frame = EffectFrame {
            camera: &self.effects.camera,
            ground: &CAPTURE_GROUND,
            detail: settings.detail,
        };
        for object in objects {
            if let Preview::Character(character) = &mut object.preview {
                character.sample_capture_effect_pose(object.pose, object.placement)?;
                character.advance_effects(seconds, frame);
            }
        }
        Ok(())
    }

    pub(super) fn has_attachments(&self) -> bool {
        self.attached.is_some()
    }

    pub(super) fn render(
        &mut self,
        assets: &Assets,
        objects: &mut [Object],
        view: &View,
    ) -> Result<RgbaImage> {
        let prepared = self.prepare(assets, objects, view)?;
        self.output.render(view.clear, |pass| prepared.present(pass))?;
        Ok(self.output.read_back()?)
    }

    /// Draws at `size` from now on: the scene target and the off-screen output are made again at the new size.
    pub(crate) fn resize(
        &mut self,
        assets: &Assets,
        options: cs_render::RenderOptions,
        size: PixelSize,
    ) -> Result<()> {
        if size != self.size {
            self.target = self.classic.create_target(size)?;
            self.output = OffscreenTarget::with_device(&assets.gpu, size, options)?;
            self.size = size;
        }
        Ok(())
    }

    /// Records the objects and the effects' current state for one frame, to be presented into a scene pass.
    pub(crate) fn prepare(
        &mut self,
        assets: &Assets,
        objects: &mut [Object],
        view: &View,
    ) -> Result<cs_render::passes::PreparedScene> {
        let profile = &assets.profile.profile;
        let mut view = view.clone();
        view.camera = view
            .camera
            .with_pixel_center_offset(self.size, cs_render::settings::pixel_center_offset(profile));
        let gpu = &assets.gpu;
        let limit = gpu.device().limits().max_buffer_size;
        let mut lines = Lines::new(view.clip(), limit);
        let mut grid = Lines::new(view.clip(), limit);
        if view.debug.grid {
            grid.grid(20);
        }
        let draws = ObjectDraws::prepare(assets, &self.characters, objects, &view, &mut lines, None)?;
        let scene = Scene {
            camera: view.camera,
            ambient: view.ambient,
            fog: view.fog,
            lighting: assets.profile.lighting,
        };
        let mut frame =
            self.classic
                .begin_frame_with_lights(scene, assets.profile.material, self.passes, &view.lights);
        draws.submit(&mut frame, &view)?;

        let mut primitives = self.effects.primitives();
        if self.omit_particles {
            primitives.retain(|primitive| !primitive.is_particle());
        }
        let mesh_count = primitives
            .iter()
            .filter(|primitive| matches!(primitive, Primitive::MeshPart { .. }))
            .count();
        if self.meshes.len() < mesh_count {
            self.meshes.resize_with(mesh_count, EffectMeshInstance::default);
        }
        let mut meshes = self.meshes.iter_mut();
        let mesh_settings = MeshProfileSettings::from_profile(profile);
        let mut resolve_texture = |id: &str| -> Option<MaterialTexture> {
            self.effects
                .textures
                .get_mut(id)?
                .views(Duration::ZERO, true)
                .first
        };
        let mut effects = EffectDraw;
        for primitive in &primitives {
            if let Primitive::MeshPart { shape, .. } = primitive {
                let slot = meshes.next().ok_or("missing effect mesh slot")?;
                let shape = self
                    .effects
                    .shapes
                    .get(shape.as_ref())
                    .ok_or("missing effect mesh shape")?;
                if let Some(mesh) = slot.prepare(gpu, mesh_settings, primitive, EffectMeshAsset::Shape(shape))
                {
                    effects.draw_mesh(&mut frame, mesh, &mut resolve_texture)?;
                }
            } else {
                effects.draw(
                    &mut frame,
                    std::slice::from_ref(primitive),
                    &mut resolve_texture,
                    |_| None,
                )?;
            }
        }

        if let Some(effects) = &mut self.attached {
            let settings = effects.settings;
            let effect_frame = EffectFrame {
                camera: &self.effects.camera,
                ground: &CAPTURE_GROUND,
                detail: settings.detail,
            };
            let primitives = effects.character_primitives();
            primitives.clear();
            for object in objects {
                if let Preview::Character(character) = &object.preview {
                    character.draw_effects(effect_frame, settings, primitives);
                }
            }
            effects
                .prepare_characters(gpu, self.omit_particles)
                .submit_other(&mut frame)?;
        }

        let grid = grid.upload(gpu);
        let lines = lines.upload(gpu);
        let prepared = self
            .target
            .prepare(frame, view.clear, |stage, pass| match stage {
                ScenePass::Shapes => self.lines.draw(pass, &grid),
                ScenePass::WorldUi => self.lines.draw(pass, &lines),
                _ => {}
            })?;
        Ok(prepared)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use cs_formats::effect::{
        BillboardMode, BillboardPart, EffectPart, EmitKind, FaceCamera, GroundPart, MeshPart, PartCommon,
        ParticlePart,
    };
    use cs_formats::mesh::BlendFactor;

    use super::*;

    /// The synthetic package's mesh part shape.
    const SHAPE: &str = "meshes/shape_banner.glb";

    fn shape() -> &'static ShapeAsset {
        static SHAPE_ASSET: OnceLock<ShapeAsset> = OnceLock::new();
        SHAPE_ASSET.get_or_init(|| {
            let files = cs_testdata::build_files().unwrap();
            ShapeAsset::from_slice(&files[SHAPE]).unwrap()
        })
    }

    /// A camera at (0, 1, 8) looking down -z, with an unbounded view.
    fn camera() -> EffectCamera {
        EffectCamera {
            eye: Vec3::new(0.0, 1.0, 8.0),
            look_at: Vec3::new(0.0, 1.0, 0.0),
            direction: Vec3::NEG_Z,
            rotation: Mat3::IDENTITY,
            near: 0.25,
            vertical_fov: 1.0,
            far: f32::INFINITY,
            aspect: None,
        }
    }

    /// One `bundle` instance at the origin, started at once, with the part factories [`Effects::load`] uses (their
    /// default tunings) and the synthetic mesh part shape.
    fn effects_of(bundle: Effect) -> Effects {
        let shapes = BTreeMap::from([(SHAPE.to_owned(), Arc::new(MeshShape::new(shape())))]);
        let factories = PartFactories {
            particle: particle::factory(ParticleTuning::default(), |_| None),
            billboard: BillboardTuning::default().factory(),
            mesh_part: MeshTuning::default().factory(move |id| shapes.get(id).cloned()),
        };
        let mut runtime = EffectRuntime::<()>::new(SEED).with_factories(factories);
        let bundle = Arc::new(bundle);
        let instance = runtime.create_persistent(Arc::clone(&bundle)).unwrap();
        Effects {
            instances: vec![Scheduled {
                start_tick: 0,
                bundle,
                instance,
            }],
            runtime,
            part_bounds: BTreeMap::from([(SHAPE.to_owned(), shape_part_bounds(shape()))]),
            tick: None,
            step: DEFAULT_SEQUENCE_STEP,
            unstepped: 0.0,
            camera: camera(),
            detail: EffectDetail::Full,
            textures: BTreeMap::new(),
            shapes: BTreeMap::new(),
        }
    }

    fn common(offset: [f32; 3], life: f32) -> PartCommon {
        PartCommon {
            state: 0b0001_0011,
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::InvSrcAlpha,
            start_time: 0.0,
            life,
            fade_in: 0.0,
            fade_out: 0.0,
            show_time: 0.0,
            hide_time: 0.0,
            offset,
            velocity: [0.0; 3],
            acceleration: [0.0; 3],
            spin: [0.0; 3],
            frame_rate: 0.0,
            frame_flags: 0,
            frames: vec![Some("textures/frame.ktx2".into())],
        }
    }

    fn bundle(life: f32, parts: Vec<EffectPart>) -> Effect {
        Effect {
            life,
            speed: 0.0,
            shake_delay: 0.0,
            forward: 1,
            flags: 0,
            parts,
        }
    }

    fn mesh_part(common: PartCommon, base_scale: f32, grow: f32) -> EffectPart {
        EffectPart {
            common: PartCommon {
                frames: Vec::new(),
                ..common
            },
            kind: PartKind::Mesh(MeshPart {
                shape: SHAPE.into(),
                shape_rate: 12.0,
                flags: 0,
                face_camera: FaceCamera::None,
                uv_scroll: [0.0; 2],
                base_scale: [base_scale; 3],
                grow: [grow; 3],
                grow_acceleration: [0.0; 3],
            }),
        }
    }

    fn ground_part(common: PartCommon) -> EffectPart {
        EffectPart {
            common,
            kind: PartKind::Ground(GroundPart {
                size: [1.0; 2],
                grow: [0.0; 2],
                lift: 0.0,
                flags: 0,
            }),
        }
    }

    /// One burst of `burst` particles spread over 360° at 6 m/s with gravity 2, sizes `size` and lives `life`, no
    /// colour keys (full alpha through each particle's life) and no growth; emitted on the part's first live step.
    fn burst(burst: u16, size: [f32; 2], life: [f32; 2]) -> ParticlePart {
        ParticlePart {
            max_particles: burst,
            burst,
            emit_kind: EmitKind::Spread,
            flags: 0,
            size_min: size[0],
            size_max: size[1],
            life_min: life[0],
            life_max: life[1],
            box_min: [0.0; 3],
            box_max: [0.0; 3],
            emit_interval: 10.0,
            spread: 360.0,
            gather_point: [0.0; 3],
            emit_direction: [0.0, 1.0, 0.0],
            speed: 6.0,
            particle_spin: 0.0,
            gravity: 2.0,
            texture_spin: 0.0,
            grow: [0.0; 2],
            keys: Vec::new(),
            emitter_shape: None,
            emitter_rate: 0.0,
            thin_near: 0.0,
            thin_far: 0.0,
        }
    }

    /// `particle` as a part at `offset` that is live for 0.1 s.
    fn particles(offset: [f32; 3], particle: ParticlePart) -> EffectPart {
        EffectPart {
            common: common(offset, 0.1),
            kind: PartKind::Particle(particle),
        }
    }

    fn drawn(draws: LoopDraws) -> Aabb {
        match draws {
            LoopDraws::Drawn(bounds) => bounds,
            LoopDraws::Nothing(reason) => panic!("nothing drawn: {reason}"),
        }
    }

    /// The world boxes of the mesh parts the shown instance draws over `seconds` of play at the fixed step (and the
    /// step after), each its shape part's mesh bounds placed by the draw's matrix, found here from the shape itself.
    fn shown_mesh_boxes(effects: &mut Effects, seconds: f64) -> Vec<(Vec3, Vec3)> {
        let shape = shape();
        let mut boxes = Vec::new();
        // The first advance starts the instance; each later one steps it.
        for _ in 0..(seconds / effects.step).ceil() as u32 + 2 {
            effects.advance_looping(effects.step);
            for primitive in effects.primitives() {
                let Primitive::MeshPart {
                    part,
                    world_from_mesh,
                    alpha,
                    ..
                } = primitive
                else {
                    continue;
                };
                if alpha == 0 {
                    continue;
                }
                let mesh = &shape.mesh_asset().meshes()[shape.parts()[part].mesh];
                let corners = [mesh.bounds.min, mesh.bounds.max].map(Vec3::from);
                let mut placed = (Vec3::INFINITY, Vec3::NEG_INFINITY);
                for corner in 0..8_usize {
                    let local = Vec3::new(
                        corners[corner & 1].x,
                        corners[(corner >> 1) & 1].y,
                        corners[(corner >> 2) & 1].z,
                    );
                    let world = world_from_mesh.transform_point3(local);
                    placed = (placed.0.min(world), placed.1.max(world));
                }
                boxes.push(placed);
            }
        }
        boxes
    }

    fn assert_holds(bounds: Aabb, boxes: &[(Vec3, Vec3)]) {
        assert!(!boxes.is_empty(), "the shown instance drew no mesh part");
        let slack = Vec3::splat(1e-3);
        for (min, max) in boxes {
            assert!(
                bounds.min.cmple(*min + slack).all() && bounds.max.cmpge(*max - slack).all(),
                "{bounds:?} does not hold the drawn mesh part {min} to {max}"
            );
        }
        // And no more than they are: the union of what is drawn.
        let min = boxes.iter().fold(Vec3::INFINITY, |all, (min, _)| all.min(*min));
        let max = boxes
            .iter()
            .fold(Vec3::NEG_INFINITY, |all, (_, max)| all.max(*max));
        assert!(
            bounds.min.abs_diff_eq(min, 1e-3) && bounds.max.abs_diff_eq(max, 1e-3),
            "{bounds:?} is not the drawn {min} to {max}"
        );
    }

    // ENG-160 (a): a mesh part raised and set off-centre, much larger than the viewport's default 2 m box, is held
    // whole by its loop bounds: the union of its placed shape bounds over the loop, scale, growth and offset included.
    #[test]
    fn eng_160_effect_loop_bounds_hold_a_large_raised_mesh_part() {
        let mut part = mesh_part(common([4.0, 6.0, -3.0], 0.8), 6.0, 2.0);
        part.common.velocity = [0.0, 1.0, 0.0];
        let mut effects = effects_of(bundle(1.0, vec![part]));
        let bounds = drawn(effects.loop_draws(EmptyFrame::Skip, false).unwrap());
        assert_holds(bounds, &shown_mesh_boxes(&mut effects, 1.0));
        let size = bounds.max - bounds.min;
        assert!(
            size.max_element() > 4.0,
            "{bounds:?} is no larger than the default box"
        );
        assert!(
            bounds.center().distance(Vec3::new(4.0, 6.0, -3.0)) < size.max_element(),
            "{bounds:?} is not around the part's offset"
        );
    }

    // ENG-160 (b): a small particle burst's loop bounds are small and around its emitter, each particle's quad as the
    // sphere it turns in.
    #[test]
    fn eng_160_effect_loop_bounds_of_small_particles_sit_around_their_emitter() {
        let emitter = Vec3::new(1.5, 0.5, -1.0);
        let part = EffectPart {
            common: common(emitter.into(), 0.3),
            kind: PartKind::Particle(ParticlePart {
                max_particles: 8,
                burst: 2,
                emit_kind: EmitKind::Spread,
                flags: 0,
                size_min: 0.05,
                size_max: 0.1,
                life_min: 0.2,
                life_max: 0.3,
                box_min: [-0.05; 3],
                box_max: [0.05; 3],
                emit_interval: 0.05,
                spread: 20.0,
                gather_point: [0.0; 3],
                emit_direction: [0.0, 1.0, 0.0],
                speed: 0.5,
                particle_spin: 0.0,
                gravity: 0.0,
                texture_spin: 0.0,
                grow: [0.0; 2],
                keys: vec![[255; 4]],
                emitter_shape: None,
                emitter_rate: 0.0,
                thin_near: 0.0,
                thin_far: 0.0,
            }),
        };
        let mut effects = effects_of(bundle(0.0, vec![part]));
        let bounds = drawn(effects.loop_draws(EmptyFrame::Skip, false).unwrap());
        let size = bounds.max - bounds.min;
        assert!(size.max_element() < 1.0, "{bounds:?} is not small");
        assert!(size.min_element() > 0.0, "{bounds:?} holds no particle's size");
        assert!(
            bounds.min.cmple(emitter).all() && bounds.max.cmpge(emitter).all(),
            "{bounds:?} does not hold the emitter at {emitter}"
        );
        // Particles alone are left out when the capture omits them.
        assert_eq!(
            effects.loop_draws(EmptyFrame::Skip, true).unwrap(),
            LoopDraws::Nothing(NothingDrawn::NothingVisible)
        );
    }

    /// The half-extents of `bounds` about `centre`, the larger side on each axis.
    fn reach(bounds: Aabb, centre: Vec3) -> Vec3 {
        (bounds.max - centre).max(centre - bounds.min)
    }

    // ENG-160 (e): a burst whose particles shrink to nothing while they fly on (grow -1 m/s, sizes 0.3 to 0.6, lives 0.6
    // to 0.9 s at 6 m/s) is framed by where its particles still have a size. The runtime holds a shrunk particle's
    // size at 0 (FXR-035 step 4), a quad of no area that draws nothing, so it does not count. A particle of size σ
    // draws while its age t < σ ≤ 0.6 s: it is within 6 × 0.6 m of the emitter, plus its gravity drop
    // (2 × 0.6 × (0.6 + dt) / 2 < 0.4 m, down only) and its quad's corner distance (≤ 0.6 × √½ < 0.43 m). Unshrunk,
    // the particles would reach about 6 × 0.9 = 5.4 m.
    #[test]
    fn eng_160_effect_loop_bounds_leave_out_particles_shrunk_to_nothing() {
        let emitter = Vec3::new(0.0, 1.0, 0.0);
        let mut shrinking = burst(30, [0.3, 0.6], [0.6, 0.9]);
        shrinking.grow = [-1.0, -1.0];
        let effect = bundle(
            0.0,
            vec![
                ground_part(common([0.0; 3], 0.5)),
                particles(emitter.into(), shrinking),
            ],
        );
        let bounds = drawn(effects_of(effect).loop_draws(EmptyFrame::Skip, false).unwrap());
        let visible_reach = 6.0 * 0.6 + 0.4 + 0.43;
        let shrunk_reach = reach(bounds, emitter);
        assert!(
            shrunk_reach.max_element() < visible_reach,
            "{bounds:?} reaches {shrunk_reach} from the emitter, past the {visible_reach} m its particles draw in"
        );
        // The particles count while they still have a size: well past the 1 m ground fan.
        assert!(shrunk_reach.max_element() > 2.0, "{bounds:?} holds no particle");

        // The same burst without the shrinking reaches past that, so the bound above is not loose.
        let unshrunk = bundle(
            0.0,
            vec![particles(emitter.into(), burst(30, [0.3, 0.6], [0.6, 0.9]))],
        );
        let unshrunk = drawn(effects_of(unshrunk).loop_draws(EmptyFrame::Skip, false).unwrap());
        assert!(
            reach(unshrunk, emitter).max_element() > 5.0,
            "{unshrunk:?} is not the unshrunk burst's reach"
        );
    }

    // ENG-160 (f): the runtime draws a particle at max(0, size) on each axis (FXR-035 step 4), never a mirrored quad,
    // so a particle of size 0 or below draws nothing and does not count, even far from the rest and in a two-sided
    // part; one that starts below 0 and grows counts once its size is above 0.
    #[test]
    fn eng_160_effect_loop_bounds_leave_out_particles_of_no_size_until_they_grow_one() {
        let far = [40.0, 0.0, 0.0];
        let draws = |parts| {
            effects_of(bundle(0.0, parts))
                .loop_draws(EmptyFrame::Skip, false)
                .unwrap()
        };
        let near = || ground_part(common([0.0; 3], 0.5));
        let bounds = drawn(draws(vec![
            near(),
            particles(far, burst(4, [0.0, 0.0], [0.5, 0.5])),
        ]));
        assert!(
            reach(bounds, Vec3::ZERO).max_element() < 1.0,
            "{bounds:?} holds the far particles of size 0"
        );
        // Below 0 from the start: two-sided (state bit 1), so a mirrored quad would show.
        let negative = burst(4, [-1.0, -0.5], [0.5, 0.5]);
        assert_eq!(particles(far, negative.clone()).common.state & 2, 2);
        let bounds = drawn(draws(vec![near(), particles(far, negative.clone())]));
        assert!(
            reach(bounds, Vec3::ZERO).max_element() < 1.0,
            "{bounds:?} holds the far particles of negative size"
        );
        assert_eq!(
            draws(vec![particles(far, negative.clone())]),
            LoopDraws::Nothing(NothingDrawn::NothingVisible)
        );
        // Growing out of it at 4 m/s: sizes above 0 from 0.25 s at most, when the particles are out at 6 m/s.
        let growing = ParticlePart {
            grow: [4.0, 4.0],
            ..negative
        };
        let bounds = drawn(draws(vec![particles(far, growing)]));
        assert!(
            reach(bounds, Vec3::from(far)).max_element() > 1.5,
            "{bounds:?} does not hold the grown particles"
        );
    }

    /// A billboard part facing the camera from its place (camera pull 0), `width` by 1 m, growing by `grow` m/s.
    fn facing_billboard(common: PartCommon, width: f32, grow: [f32; 2]) -> EffectPart {
        EffectPart {
            common,
            kind: PartKind::Billboard(BillboardPart {
                board_count: 1,
                mode: BillboardMode::Facing,
                flags: 0,
                width,
                height: 1.0,
                camera_pull: 0.0,
                grow,
                grow_acceleration: [0.0; 2],
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                turn_rate: 0.0,
                turn_axis: [0.0, 1.0, 0.0],
            }),
        }
    }

    /// The synthetic mesh part with base scale `scale` per axis and no growth.
    fn scaled_mesh_part(common: PartCommon, scale: [f32; 3]) -> EffectPart {
        let mut part = mesh_part(common, 1.0, 0.0);
        if let PartKind::Mesh(mesh) = &mut part.kind {
            mesh.base_scale = scale;
        }
        part
    }

    // ENG-160 (g): parts that draw with no area are left out, wherever they are: a billboard of width 0, ground fans of
    // size 0 on one or both axes, and mesh parts scaled to a point or a line (0 on all axes, or on two). A mesh part
    // scaled 0 on one axis only still draws its shape flat, and counts.
    #[test]
    fn eng_160_effect_loop_bounds_leave_out_parts_drawn_with_no_area() {
        let at = |offset| common(offset, 0.5);
        let ground = |offset, size| EffectPart {
            common: at(offset),
            kind: PartKind::Ground(GroundPart {
                size,
                grow: [0.0; 2],
                lift: 0.0,
                flags: 0,
            }),
        };
        let nothing = vec![
            facing_billboard(at([40.0, 0.0, 0.0]), 0.0, [0.0; 2]),
            ground([0.0, 0.0, 40.0], [0.0, 1.0]),
            ground([0.0, 0.0, -40.0], [0.0, 0.0]),
            scaled_mesh_part(at([-40.0, 0.0, 0.0]), [0.0; 3]),
            scaled_mesh_part(at([0.0, 40.0, 0.0]), [0.0, 0.0, 1.0]),
        ];
        let draws = |parts| {
            effects_of(bundle(0.0, parts))
                .loop_draws(EmptyFrame::Skip, false)
                .unwrap()
        };
        assert_eq!(
            draws(nothing.clone()),
            LoopDraws::Nothing(NothingDrawn::NothingVisible)
        );
        let mut parts = nothing;
        parts.push(ground([0.0; 3], [1.0, 1.0]));
        let bounds = drawn(draws(parts));
        assert!(
            reach(bounds, Vec3::ZERO).max_element() <= 0.5 + 1e-4,
            "{bounds:?} holds a part drawn with no area"
        );
        // Flat on x only: the shape still draws, so it counts.
        let flat = drawn(draws(vec![scaled_mesh_part(
            at([-40.0, 0.0, 0.0]),
            [0.0, 1.0, 1.0],
        )]));
        assert!(
            (flat.center().x + 40.0).abs() < 1e-3 && flat.max.x - flat.min.x < 1e-3,
            "{flat:?} is not the flat mesh part"
        );
        assert!(
            (flat.max - flat.min).max_element() > 0.1,
            "{flat:?} is not the flat mesh part"
        );
    }

    // ENG-160 (h): a billboard whose width shrinks through 0 (FXR-040 does not clamp it) is mirrored after, and its
    // quad shows its back to the camera. The renderer culls back faces of a one-sided part (state bit 1 clear), so
    // the mirrored quad counts only in a two-sided part. Moving at 10 m/s, the one-sided billboard is framed where it
    // has its front (width 1 - 4t > 0, before 0.25 s), the two-sided one to the end of its 1 s life.
    #[test]
    fn eng_160_effect_loop_bounds_count_a_mirrored_billboard_only_where_it_is_not_culled() {
        let moving = |state| PartCommon {
            state,
            velocity: [10.0, 0.0, 0.0],
            ..common([0.0; 3], 1.0)
        };
        let bounds = |state, grow| {
            let part = facing_billboard(moving(state), 1.0, grow);
            drawn(
                effects_of(bundle(0.0, vec![part]))
                    .loop_draws(EmptyFrame::Skip, false)
                    .unwrap(),
            )
        };
        let one_sided = 0b0001_0001;
        let two_sided = 0b0001_0011;
        // Unmirrored, a one-sided billboard faces the camera and counts throughout.
        let front = bounds(one_sided, [0.0; 2]);
        assert!(
            front.max.x > 9.5,
            "{front:?} lost the one-sided billboard's front"
        );
        let culled = bounds(one_sided, [-4.0, 0.0]);
        assert!(
            culled.max.x < 2.5 + 0.75 && culled.max.x > 2.0,
            "{culled:?} is not the one-sided billboard before it turns its back"
        );
        let mirrored = bounds(two_sided, [-4.0, 0.0]);
        assert!(
            mirrored.max.x > 9.5,
            "{mirrored:?} lost the two-sided mirrored billboard"
        );
    }

    // ENG-160 (i): a fade-out counts while its vertex alpha is at least one step (1/255); a fade below that is alpha
    // 0 (FXR-005), which the renderer shows as nothing. A ground fan 1 m across moves at 10 m/s and fades out over
    // 1 s to its end at part clock 1.102 s: the draw at part clock 1.0667 s has fade 0.035 (alpha 8) with its centre
    // 11 m out; the next, at 1.1 s, fade 0.002 (alpha 0) at 11.33 m.
    #[test]
    fn eng_160_effect_loop_bounds_leave_out_a_fade_below_one_alpha_step() {
        assert_eq!(cs_world::effects::math::alpha_byte(0.002), 0);
        let part = ground_part(PartCommon {
            fade_out: 1.0,
            velocity: [10.0, 0.0, 0.0],
            ..common([0.0; 3], 0.102)
        });
        let bounds = drawn(
            effects_of(bundle(0.0, vec![part]))
                .loop_draws(EmptyFrame::Skip, false)
                .unwrap(),
        );
        // The fan reaches 0.5 m past its centre.
        let last_centre = bounds.max.x - 0.5;
        assert!(
            (10.9..11.1).contains(&last_centre),
            "{bounds:?} ends at a centre of {last_centre}, not at the last step with alpha above 0"
        );
    }

    // ENG-160: drawn_box on single draws: a line trail whose ends meet, a mesh part with empty or point bounds, a
    // one-sided quad seen from behind and a quad of no area (which is not counted as an empty frame either).
    #[test]
    fn eng_160_a_line_trail_or_mesh_part_with_no_extent_draws_nothing() {
        let eye = Vec3::new(0.0, 0.0, 8.0);
        let none = BTreeMap::new();
        let trail = |tail: Vec3| Primitive::LineTrail {
            vertices: [Vec3::ZERO, tail].map(|position| cs_world::effects::TrailVertex {
                position,
                colour: [255; 4],
            }),
        };
        assert_eq!(
            drawn_box(&trail(Vec3::ZERO), EmptyFrame::Skip, &none, eye),
            Err(Unseen::Other)
        );
        assert_eq!(
            drawn_box(&trail(Vec3::X), EmptyFrame::Skip, &none, eye),
            Ok((Vec3::ZERO, Vec3::X))
        );

        let surface = |state, texture: Option<&str>| cs_world::effects::EffectSurface {
            texture: texture.map(Into::into),
            state,
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::InvSrcAlpha,
            sort_distance: 0.0,
        };
        let mesh = |bounds: [[f32; 3]; 2]| {
            let parts = BTreeMap::from([(
                "mesh".to_owned(),
                vec![Some(Bounds {
                    min: bounds[0],
                    max: bounds[1],
                })],
            )]);
            let draw = Primitive::MeshPart {
                shape: "mesh".into(),
                part: 0,
                world_from_mesh: Mat4::IDENTITY,
                uv_offset: glam::Vec2::ZERO,
                lod: 0.0,
                alpha: 255,
                surface: surface(0, Some("textures/frame.ktx2")),
            };
            drawn_box(&draw, EmptyFrame::Skip, &parts, eye)
        };
        assert_eq!(mesh([[1.0; 3], [0.0; 3]]), Err(Unseen::Other));
        assert_eq!(mesh([[1.0; 3], [1.0; 3]]), Err(Unseen::Other));
        assert_eq!(
            mesh([[0.0; 3], [1.0, 1.0, 0.0]]),
            Ok((Vec3::ZERO, Vec3::new(1.0, 1.0, 0.0)))
        );

        let quad = |width: f32, state, texture| Primitive::Quad {
            vertices: cs_world::effects::math::QUAD_CORNERS.map(|(corner, uv)| {
                cs_world::effects::EffectVertex {
                    position: (corner * glam::Vec2::new(width, 1.0)).extend(0.0),
                    uv,
                    colour: [255; 4],
                }
            }),
            surface: surface(state, texture),
            is_particle: false,
        };
        let texture = Some("textures/frame.ktx2");
        assert!(drawn_box(&quad(1.0, 0, texture), EmptyFrame::Skip, &none, eye).is_ok());
        assert_eq!(
            drawn_box(&quad(-1.0, 0, texture), EmptyFrame::Skip, &none, eye),
            Err(Unseen::Other)
        );
        assert!(drawn_box(&quad(-1.0, 2, texture), EmptyFrame::Skip, &none, eye).is_ok());
        // Seen from behind, the unmirrored one-sided quad is culled and the mirrored one is not.
        assert_eq!(
            drawn_box(&quad(1.0, 0, texture), EmptyFrame::Skip, &none, -eye),
            Err(Unseen::Other)
        );
        assert!(drawn_box(&quad(-1.0, 0, texture), EmptyFrame::Skip, &none, -eye).is_ok());
        assert_eq!(
            drawn_box(&quad(0.0, 2, None), EmptyFrame::Skip, &none, eye),
            Err(Unseen::Other)
        );
        assert_eq!(
            drawn_box(&quad(1.0, 2, None), EmptyFrame::Skip, &none, eye),
            Err(Unseen::EmptyFrame)
        );
    }

    // ENG-160 (c): a bundle that draws nothing in its loop says why: no parts; a part that starts after the bundle's
    // life; a part at alpha 0 throughout (a fade-in far longer than the life); a part with only empty frames, which
    // the profile skips (FXR-071) and draws once the profile draws empty frames untextured.
    #[test]
    fn eng_160_an_effect_that_draws_nothing_in_its_loop_says_why() {
        let draws = |effect: Effect, empty_frame| effects_of(effect).loop_draws(empty_frame, false).unwrap();
        assert_eq!(
            draws(bundle(0.5, Vec::new()), EmptyFrame::Skip),
            LoopDraws::Nothing(NothingDrawn::NoParts)
        );
        let late = PartCommon {
            start_time: 0.6,
            ..common([0.0; 3], 1.0)
        };
        assert_eq!(
            draws(bundle(0.5, vec![ground_part(late)]), EmptyFrame::Skip),
            LoopDraws::Nothing(NothingDrawn::NoPartStarts)
        );
        let faint = PartCommon {
            fade_in: 1000.0,
            ..common([0.0; 3], 1.0)
        };
        assert_eq!(
            draws(bundle(0.5, vec![ground_part(faint)]), EmptyFrame::Skip),
            LoopDraws::Nothing(NothingDrawn::NothingVisible)
        );
        let empty = PartCommon {
            frames: vec![None],
            ..common([0.0; 3], 1.0)
        };
        let billboard = EffectPart {
            common: empty,
            kind: PartKind::Billboard(BillboardPart {
                board_count: 1,
                mode: BillboardMode::Screen,
                flags: 0,
                width: 0.5,
                height: 0.5,
                camera_pull: 0.0,
                grow: [0.0; 2],
                grow_acceleration: [0.0; 2],
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                turn_rate: 0.0,
                turn_axis: [0.0, 1.0, 0.0],
            }),
        };
        assert_eq!(
            draws(bundle(0.5, vec![billboard.clone()]), EmptyFrame::Skip),
            LoopDraws::Nothing(NothingDrawn::EmptyFrames)
        );
        // An empty frame that is also transparent is transparent first.
        let faint_and_empty = EffectPart {
            common: PartCommon {
                fade_in: 1000.0,
                ..billboard.common.clone()
            },
            ..billboard.clone()
        };
        assert_eq!(
            draws(bundle(0.5, vec![faint_and_empty]), EmptyFrame::Skip),
            LoopDraws::Nothing(NothingDrawn::NothingVisible)
        );
        drawn(draws(bundle(0.5, vec![billboard]), EmptyFrame::Untextured));
    }

    // ENG-160 (d): with life 0 everywhere the effect stays live until stopped, so its loop is the fixed sampling
    // window, over which a growing mesh part is still framed whole.
    #[test]
    fn eng_160_an_effect_with_life_0_everywhere_is_sampled_over_the_fixed_window() {
        let effect = bundle(0.0, vec![mesh_part(common([0.0, 1.0, 0.0], 0.0), 2.0, 3.0)]);
        assert_eq!(loop_seconds(&effect), UNENDING_SAMPLE_SECONDS);
        let mut effects = effects_of(effect);
        let bounds = drawn(effects.loop_draws(EmptyFrame::Skip, false).unwrap());
        assert_holds(bounds, &shown_mesh_boxes(&mut effects, UNENDING_SAMPLE_SECONDS));
    }

    // ENG-160: a loop's length is the bundle's life, else its parts' latest end, and a long loop is sampled in at most
    // MAX_LOOP_SAMPLES wider steps that still reach its end.
    #[test]
    fn eng_160_effect_loop_length_and_its_step_cap() {
        let timed = PartCommon {
            start_time: 0.5,
            fade_in: 0.25,
            fade_out: 0.5,
            ..common([0.0; 3], 1.0)
        };
        assert_eq!(loop_seconds(&bundle(3.0, vec![ground_part(timed.clone())])), 3.0);
        assert_eq!(loop_seconds(&bundle(0.0, vec![ground_part(timed)])), 2.25);
        assert_eq!(loop_seconds(&bundle(0.0, Vec::new())), 0.0);
        // A part that appears only near the end of a 100 s life is still sampled, in capped steps.
        let last = PartCommon {
            start_time: 98.9,
            ..common([50.0, 0.0, 0.0], 1.0)
        };
        let mut effects = effects_of(bundle(100.0, vec![ground_part(last)]));
        let bounds = drawn(effects.loop_draws(EmptyFrame::Skip, false).unwrap());
        assert!((bounds.center().x - 50.0).abs() < 1e-3, "{bounds:?}");
    }

    #[test]
    fn t_fxr_13_effect_capture_rounds_frames_and_uses_only_part_ground_lift() {
        let step = 0.05;
        let mut runtime = EffectRuntime::<()>::new(SEED);
        let bundle = Arc::new(Effect {
            life: 0.2,
            speed: 0.0,
            shake_delay: 0.0,
            forward: 1,
            flags: 0,
            parts: vec![EffectPart {
                common: PartCommon {
                    state: 0,
                    src_factor: BlendFactor::One,
                    dst_factor: BlendFactor::Zero,
                    start_time: 0.1,
                    life: 0.0,
                    fade_in: 0.0,
                    fade_out: 0.0,
                    show_time: 0.0,
                    hide_time: 0.0,
                    offset: [0.0, 2.0, 0.0],
                    velocity: [30.0, 0.0, 0.0],
                    acceleration: [0.0; 3],
                    spin: [0.0; 3],
                    frame_rate: 0.0,
                    frame_flags: 0,
                    frames: vec![None],
                },
                kind: PartKind::Ground(GroundPart {
                    size: [1.0; 2],
                    grow: [0.0; 2],
                    lift: 0.25,
                    flags: 0,
                }),
            }],
        });
        let instance = runtime.create_persistent(Arc::clone(&bundle)).unwrap();
        let mut effects = Effects {
            instances: vec![Scheduled {
                start_tick: trigger_tick(0.06, step).unwrap(),
                bundle,
                instance,
            }],
            runtime,
            part_bounds: BTreeMap::new(),
            tick: None,
            step,
            unstepped: 0.0,
            camera: EffectCamera {
                eye: Vec3::Y,
                look_at: Vec3::ZERO,
                direction: Vec3::NEG_Y,
                rotation: Mat3::IDENTITY,
                near: 0.25,
                vertical_fov: 1.0,
                far: f32::INFINITY,
                aspect: None,
            },
            detail: EffectDetail::Full,
            textures: BTreeMap::new(),
            shapes: BTreeMap::new(),
        };

        effects.seek(0.11).unwrap(); // Tick 2 is the first tick at or after the trigger.
        assert_eq!(effects.instances[0].instance.clock(), 0.0);
        effects.seek(0.14).unwrap(); // Tick 3, still below part start_time.
        assert_eq!(effects.instances[0].instance.clock(), 0.05);
        assert!(effects.primitives().is_empty());
        effects.seek(0.19).unwrap(); // Tick 4, exactly at part start_time.
        let primitives = effects.primitives();
        let [Primitive::GroundFan { vertices, .. }] = primitives.as_slice() else {
            panic!("expected a ground fan");
        };
        assert_eq!(vertices[0].position, Vec3::new(1.5, 0.25, 0.0));
        effects.seek(0.19).unwrap();
        assert_eq!(effects.instances[0].instance.clock(), 0.1);
        effects.seek(0.30).unwrap(); // Tick 6, exactly at the bundle lifetime.
        assert_eq!(effects.primitives().len(), 1);
        effects.seek(0.35).unwrap(); // Tick 7, past the bundle lifetime.
        assert!(effects.primitives().is_empty());
    }
}
