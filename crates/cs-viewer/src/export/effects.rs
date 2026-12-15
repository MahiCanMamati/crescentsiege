//! Glows, effect plugs and attached effects (FXR-080, FXR-085) in the exported file (ENG-166).
//!
//! - **Glows:** a weapon plug with an `effect_mesh` whose item has a glow gets one node per glow layer under the plug's
//!   node, `glow:<slot>:<layer>`, rotated by the layer's yaw about the plug's y axis and pushed along the effect mesh's
//!   first normal by the layer's push, drawing the effect mesh with the skin part's frame texture as an emissive
//!   material (`KHR_materials_emissive_strength`), alpha-blended and two-sided, with how the engine blends it in its
//!   `extras`' `cs_blend`: `"add"` (destination factor one), `"alpha"` (other factors) or `"none"` (unblended). A flipbook of up to 32 frames (Q-1860) is one mesh per frame,
//!   `glow:<slot>:frame:<k>`, on a child `glow:<slot>:<layer>:frame:<k>` of each layer whose scale is 1 while the
//!   layer shows frame k and 0 otherwise: `STEP` keys in every clip, the frame being the skin part's (FXR-040, its
//!   frame rate and `loop_frames`) plus the layer's frame offset, with the clock at the clip's start. A longer flipbook
//!   draws the frame each layer starts on, on the layer's node. The push's sawtooth pulse (FXR-085's o, with the clock
//!   at the clip's start) is a translation channel of every clip's animation, and the layer's `extras` carry the pulse,
//!   the frames and the jitter. A glow's tails are `fx:` nodes on the plug.
//! - **Particles, billboards, ground boards and effect meshes** of effect plugs (FXF-020) and of a plug's attached
//!   effect (FXR-080): a node `fx:<effect ID>:<part index>` on the entry's joint at its offset, its `extras` holding
//!   the effect, the part's type, its shared fields and its type's parameters, and where it came from. A particle,
//!   billboard or ground board's node is empty; an effect mesh's holds its shape (see [`super::effect_mesh`]).
//! - **Emissive pulses** (ITM-087) of worn items' parts and hand plugs: the material's `emissiveFactor`, animated with
//!   `KHR_animation_pointer` over every clip's length from the pulse's start, its timing also in the material's
//!   `extras`.

use cs_formats::character::plug::Plug;
use cs_formats::effect::{
    self, BUNDLE_SUFFIX, BillboardMode, Effect, EffectPlugEntry, EmitKind, FaceCamera, GLOW_SUFFIX,
    PartCommon, PartKind, PlugShow,
};
use cs_formats::mesh::{Blend, Material, TextureSource};
use cs_pack_core::{AssetId, Resolver};
use cs_profile::engine::items::EmissiveTiming;
use cs_world::effects::table::{EffectAsset, EffectTable, read_asset};
use glam::{Quat, Vec3};
use serde_json::{Value, json};

use super::ExportError;
use super::effect_mesh::RootMotion;
use super::glb::{number, numbers};
use super::material::Glowing;
use super::scene::{Exporter, Geometry, model_space_mesh, source};

/// A value animated beside the skeleton, written in every clip's animation over its length.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Pulse {
    /// A glow layer's push (FXR-085): the node's translation is `direction` × (amplitude × frac(t × rate) − offset).
    Push {
        node: usize,
        direction: [f32; 3],
        amplitude: f32,
        offset: f32,
        rate: f32,
    },
    /// A worn item's emissive pulse (ITM-087) on a material's `emissiveFactor`.
    Emissive { material: usize, timing: EmissiveTiming },
    /// An effect mesh part's shape root (FXR-051), one channel per path.
    Root {
        node: usize,
        path: RootPath,
        motion: RootMotion,
    },
    /// An effect mesh part's UV scroll: the texture offset at `pointer` is `scroll` × t.
    Scroll { pointer: String, scroll: [f32; 2] },
    /// One frame of a flipbook (Q-1860, Q-1861): the node shows while `flipbook` shows `frame` and not otherwise, as
    /// STEP keys on what `shows` says.
    Frame {
        node: usize,
        flipbook: Flipbook,
        frame: usize,
        shows: Shows,
    },
}

/// How a flipbook frame's node shows or hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shows {
    /// Its scale, 1 or 0: a rigid mesh (glows, effect meshes, plugs and cloaks).
    Scale,
    /// Its `KHR_node_visibility` `visible`, through `KHR_animation_pointer`: a skinned part's mesh, whose node's own
    /// transform glTF ignores.
    Visibility,
}

/// What a flipbook shows after its last frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlipbookEnd {
    /// It starts again: `loop_frames` (FXR-040), inline material frames (MESH-022) and a `loop` sequence (TEX-030).
    Loop,
    /// Nothing: an effect part without `loop_frames`.
    Vanish,
    /// Its last frame: a `once` sequence.
    Hold,
    /// It runs back to its first frame and on again: a `ping-pong` sequence.
    PingPong,
}

/// The most frames a flipbook exports as one mesh per frame (Q-1860); a longer one shows its first frame.
pub(super) const MAX_FLIPBOOK_FRAMES: usize = 32;

/// The most frame changes a flipbook's channel holds in one clip.
const MAX_FLIPBOOK_STEPS: u32 = 100_000;

/// A texture flipbook's timing: a glow's skin part frames (FXR-040, FXR-085), an effect mesh part's frame textures
/// (FXR-050), or a part's or plug's material frames (MESH-022) or texture sequence (TEX-030, Q-1861), its clock
/// starting at the clip's start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Flipbook {
    /// The frame count N, at least 1.
    pub count: usize,
    /// Frames a second (the effect part's `frame_rate`, the material's `texture_fps`, the sequence's `frame_rate`).
    pub rate: f32,
    /// What it shows past its last frame.
    pub end: FlipbookEnd,
    /// Added to the frame index, modulo N (a glow layer's `frame_offset`).
    pub offset: usize,
}

impl Flipbook {
    /// The frame shown `clock` seconds after the flipbook started: j = floor(`clock` × rate), j modulo N when it
    /// loops, j while j < N (then `None` when it vanishes, N − 1 when it holds), j modulo 2(N − 1) folded back from
    /// N − 1 when it ping-pongs (as TEX-030's `frame_at`), then plus the offset modulo N.
    pub fn shown(&self, clock: f32) -> Option<usize> {
        let count = self.count.max(1);
        let frame = (clock * self.rate).floor().max(0.0);
        let index = match self.end {
            FlipbookEnd::Loop => frame.rem_euclid(count as f32) as usize,
            _ if frame < count as f32 => frame as usize,
            FlipbookEnd::Vanish => return None,
            FlipbookEnd::Hold => count - 1,
            FlipbookEnd::PingPong => {
                let period = 2 * (count - 1);
                let phase = frame.rem_euclid(period.max(1) as f32) as usize;
                phase.min(period - phase)
            }
        };
        Some((index + self.offset) % count)
    }

    /// The frame shown from each key time over `0..length` seconds: from 0, then each time it changes.
    fn steps(&self, length: f32) -> Vec<(f32, Option<usize>)> {
        let mut steps = vec![(0.0, self.shown(0.0))];
        let rate = self.rate.abs();
        if rate > 0.0 && rate.is_finite() {
            for j in 1..=MAX_FLIPBOOK_STEPS {
                let time = j as f32 / rate;
                if time >= length {
                    break;
                }
                // The frame over [time, next): sampled inside it, away from the boundary's rounding.
                let shown = self.shown((j as f32 + 0.5) / rate);
                if steps.last().is_some_and(|&(_, last)| last != shown) {
                    steps.push((time, shown));
                }
            }
        }
        steps
    }
}

/// Which part of a shape root's transform a [`Pulse::Root`] animates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RootPath {
    Translation,
    Rotation,
    Scale,
}

/// The value of the piecewise linear curve `points` at `t` (the last point's after it).
fn at(points: &[(f32, f32)], t: f32) -> f32 {
    let mut previous: Option<(f32, f32)> = None;
    for &(time, value) in points {
        if t <= time {
            return match previous {
                Some((t0, v0)) if time > t0 => v0 + (value - v0) * (t - t0) / (time - t0),
                _ => value,
            };
        }
        previous = Some((time, value));
    }
    previous.map_or(0.0, |(_, value)| value)
}

/// Strictly increasing points up to `length`, ending at `length`.
fn clip_to(points: Vec<(f32, f32)>, length: f32) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    for &(time, value) in &points {
        if time > length {
            break;
        }
        if out.last().is_none_or(|&(last, _)| time > last) {
            out.push((time, value));
        }
    }
    if out.last().is_none_or(|&(last, _)| length > last) {
        out.push((length, at(&points, length)));
    }
    out
}

impl Pulse {
    /// Whether the channel targets a material or a node's visibility through `KHR_animation_pointer`.
    pub fn uses_pointer(&self) -> bool {
        matches!(
            self,
            Self::Emissive { .. }
                | Self::Scroll { .. }
                | Self::Frame {
                    shows: Shows::Visibility,
                    ..
                }
        )
    }

    /// Whether the channel's values are booleans (unsigned bytes, 0 for false and 1 for true).
    pub fn boolean(&self) -> bool {
        matches!(
            self,
            Self::Frame {
                shows: Shows::Visibility,
                ..
            }
        )
    }

    /// The channel's interpolation: `STEP` for a flipbook frame, else `LINEAR`.
    pub fn interpolation(&self) -> &'static str {
        match self {
            Self::Frame { .. } => "STEP",
            _ => "LINEAR",
        }
    }

    /// The keys over `0..=length` seconds and the channel's target.
    pub fn keys(&self, length: f32) -> (Vec<f32>, Vec<Vec<f32>>, Value) {
        match self {
            Self::Root { node, path, motion } => {
                let times = motion.times(length);
                let mut previous: Option<[f32; 4]> = None;
                let values = times
                    .iter()
                    .map(|&time| {
                        let at = motion.at(time);
                        match path {
                            RootPath::Translation => at.translation.to_vec(),
                            RootPath::Scale => at.scale.to_vec(),
                            RootPath::Rotation => {
                                let mut rotation = Quat::from_array(at.rotation).normalize();
                                if let Some(previous) = previous
                                    && rotation.dot(Quat::from_array(previous)) < 0.0
                                {
                                    rotation = -rotation;
                                }
                                previous = Some(rotation.to_array());
                                rotation.to_array().to_vec()
                            }
                        }
                    })
                    .collect();
                let path = match path {
                    RootPath::Translation => "translation",
                    RootPath::Rotation => "rotation",
                    RootPath::Scale => "scale",
                };
                (times, values, json!({ "node": node, "path": path }))
            }
            Self::Scroll { pointer, scroll } => {
                let times = if length > 0.0 {
                    vec![0.0, length]
                } else {
                    vec![0.0]
                };
                let values = times
                    .iter()
                    .map(|&time| scroll.map(|speed| speed * time).to_vec())
                    .collect();
                (
                    times,
                    values,
                    json!({
                        "path": "pointer",
                        "extensions": { "KHR_animation_pointer": { "pointer": pointer } },
                    }),
                )
            }
            &Self::Frame {
                node,
                flipbook,
                frame,
                shows,
            } => {
                let width = match shows {
                    Shows::Scale => 3,
                    Shows::Visibility => 1,
                };
                let mut times = Vec::new();
                let mut values: Vec<Vec<f32>> = Vec::new();
                let mut previous = None;
                for (time, shown) in flipbook.steps(length) {
                    let scale = if shown == Some(frame) { 1.0 } else { 0.0 };
                    if previous != Some(scale) {
                        times.push(time);
                        values.push(vec![scale; width]);
                        previous = Some(scale);
                    }
                }
                if times.last().is_some_and(|&last| length > last)
                    && let Some(last) = values.last().cloned()
                {
                    times.push(length);
                    values.push(last);
                }
                let target = match shows {
                    Shows::Scale => json!({ "node": node, "path": "scale" }),
                    Shows::Visibility => json!({
                        "path": "pointer",
                        "extensions": {
                            "KHR_animation_pointer": {
                                "pointer": format!("/nodes/{node}/extensions/KHR_node_visibility/visible")
                            }
                        },
                    }),
                };
                (times, values, target)
            }
            &Self::Push {
                node,
                direction,
                amplitude,
                offset,
                rate,
            } => {
                // A sawtooth: rising over each period, falling back at its end.
                let period = 1.0 / rate;
                let gap = period * 1e-3;
                let mut points = vec![(0.0, -offset)];
                let mut k = 1.0f32;
                while (k - 1.0) * period <= length {
                    let end = k * period;
                    points.push((end - gap, amplitude * (1.0 - gap * rate) - offset));
                    points.push((end, -offset));
                    k += 1.0;
                }
                let points = clip_to(points, length);
                let values = points
                    .iter()
                    .map(|&(_, o)| direction.map(|component| component * o).to_vec())
                    .collect();
                (
                    points.iter().map(|&(time, _)| time).collect(),
                    values,
                    json!({ "node": node, "path": "translation" }),
                )
            }
            &Self::Emissive { material, timing } => {
                let mut cycle = vec![];
                if timing.rise > 0.0 {
                    cycle.push((0.0, 0.0));
                    cycle.push((timing.rise, 1.0));
                } else {
                    cycle.push((0.0, 1.0));
                }
                if timing.hold > timing.rise {
                    cycle.push((timing.hold, 1.0));
                }
                if timing.fall > timing.hold {
                    cycle.push((timing.fall, 0.0));
                }
                if timing.cycle > timing.fall {
                    cycle.push((timing.cycle, 0.0));
                }
                let mut points = Vec::new();
                if timing.cycle > 0.0 {
                    let mut start = 0.0f32;
                    while start <= length {
                        points.extend(cycle.iter().map(|&(time, value)| (start + time, value)));
                        start += timing.cycle;
                    }
                } else {
                    points = cycle;
                }
                let points = clip_to(points, length);
                (
                    points.iter().map(|&(time, _)| time).collect(),
                    points.iter().map(|&(_, value)| vec![value; 3]).collect(),
                    json!({
                        "path": "pointer",
                        "extensions": {
                            "KHR_animation_pointer": { "pointer": format!("/materials/{material}/emissiveFactor") }
                        },
                    }),
                )
            }
        }
    }
}

fn read_bytes(resolver: &Resolver, id: &str) -> Result<Vec<u8>, String> {
    let key: AssetId = id.parse().map_err(|error| format!("{error}"))?;
    resolver.read(&key).map_err(|error| error.to_string())
}

/// The effect table's asset for row `id`, by its suffix.
fn row_asset(exporter: &Exporter<'_>, id: u32, suffix: &str) -> Result<(String, EffectAsset), String> {
    let source = source(exporter.resolver);
    let table = EffectTable::open_from(exporter.profile.profile.tables(), &source)
        .map_err(|error| error.to_string())?;
    let row = table
        .get(id)
        .ok_or_else(|| format!("the effect table has no row {id}"))?;
    let asset = row
        .effect
        .filter(|asset| asset.ends_with(suffix))
        .ok_or_else(|| format!("effect row {id} does not name a {suffix}"))?
        .to_owned();
    let read = read_asset(&source, &asset).map_err(|error| error.to_string())?;
    Ok((asset, read))
}

fn bundle(resolver: &Resolver, id: &str) -> Result<Effect, String> {
    effect::read(&read_bytes(resolver, id)?).map_err(|error| error.to_string())
}

fn show(show: PlugShow) -> &'static str {
    match show {
        PlugShow::Always => "always",
        PlugShow::Moving => "moving",
        PlugShow::Periodic => "periodic",
    }
}

/// A part's shared fields (FXF-010 to FXF-012).
fn common(common: &PartCommon) -> Value {
    json!({
        "state": common.state,
        "src_factor": common.src_factor.as_str(),
        "dst_factor": common.dst_factor.as_str(),
        "start_time": number(common.start_time),
        "life": number(common.life),
        "fade_in": number(common.fade_in),
        "fade_out": number(common.fade_out),
        "hide_time": number(common.hide_time),
        "show_time": number(common.show_time),
        "offset": numbers(&common.offset),
        "velocity": numbers(&common.velocity),
        "acceleration": numbers(&common.acceleration),
        "spin": numbers(&common.spin),
        "frame_rate": number(common.frame_rate),
        "frame_flags": common.frame_flags,
        "frames": common.frames,
    })
}

/// A part's type and its type's parameters (specs/19 §2.4 to §2.7).
fn parameters(kind: &PartKind) -> (&'static str, Value) {
    match kind {
        PartKind::Particle(part) => (
            "particle",
            json!({
                "max_particles": part.max_particles,
                "burst": part.burst,
                "emit_kind": match part.emit_kind {
                    EmitKind::None => "none",
                    EmitKind::Spread => "spread",
                    EmitKind::Gather => "gather",
                },
                "flags": part.flags,
                "size": numbers(&[part.size_min, part.size_max]),
                "life": numbers(&[part.life_min, part.life_max]),
                "box_min": numbers(&part.box_min),
                "box_max": numbers(&part.box_max),
                "emit_interval": number(part.emit_interval),
                "spread": number(part.spread),
                "gather_point": numbers(&part.gather_point),
                "emit_direction": numbers(&part.emit_direction),
                "speed": number(part.speed),
                "particle_spin": number(part.particle_spin),
                "gravity": number(part.gravity),
                "texture_spin": number(part.texture_spin),
                "grow": numbers(&part.grow),
                "keys": part.keys,
                "emitter_shape": part.emitter_shape,
                "emitter_rate": number(part.emitter_rate),
            }),
        ),
        PartKind::Billboard(part) => (
            "billboard",
            json!({
                "board_count": part.board_count,
                "mode": match part.mode {
                    BillboardMode::Facing => "facing",
                    BillboardMode::Upright => "upright",
                    BillboardMode::Screen => "screen",
                },
                "flags": part.flags,
                "width": number(part.width),
                "height": number(part.height),
                "camera_pull": number(part.camera_pull),
                "grow": numbers(&part.grow),
                "grow_acceleration": numbers(&part.grow_acceleration),
                "orientation": numbers(&part.orientation),
                "turn_rate": number(part.turn_rate),
                "turn_axis": numbers(&part.turn_axis),
            }),
        ),
        PartKind::Mesh(part) => (
            "mesh",
            json!({
                "shape": part.shape,
                "shape_rate": number(part.shape_rate),
                "flags": part.flags,
                "face_camera": match part.face_camera {
                    FaceCamera::None => "none",
                    FaceCamera::Front => "front",
                    FaceCamera::Back => "back",
                },
                "uv_scroll": numbers(&part.uv_scroll),
                "base_scale": numbers(&part.base_scale),
                "grow": numbers(&part.grow),
                "grow_acceleration": numbers(&part.grow_acceleration),
            }),
        ),
        PartKind::Ground(part) => (
            "ground",
            json!({
                "size": numbers(&part.size),
                "grow": numbers(&part.grow),
                "lift": number(part.lift),
                "flags": part.flags,
            }),
        ),
    }
}

impl Exporter<'_> {
    /// One `fx:` node per part of `bundle` (asset `id`) under `parent`, at `translation`, with `origin` (where the
    /// effect came from) in its `extras`; an effect mesh part's node holds its shape.
    fn effect_nodes(
        &mut self,
        parent: usize,
        id: &str,
        bundle: &Effect,
        translation: [f32; 3],
        origin: &Value,
    ) -> Result<(), ExportError> {
        for (index, part) in bundle.parts.iter().enumerate() {
            let (kind, parameters) = parameters(&part.kind);
            let node = self.glb.node(&format!("fx:{id}:{index}"));
            self.glb.child(parent, node);
            self.glb
                .transform(node, translation, [0.0, 0.0, 0.0, 1.0], [1.0; 3])?;
            self.glb.set(
                node,
                "extras",
                json!({
                    "cs_effect": id,
                    "cs_part": index,
                    "cs_type": kind,
                    "cs_common": common(&part.common),
                    "cs_parameters": parameters,
                    "cs_origin": origin,
                    "cs_effect_life": number(bundle.life),
                    "cs_effect_speed": number(bundle.speed),
                }),
            );
            if let PartKind::Mesh(mesh) = &part.kind {
                self.effect_mesh(node, &format!("fx:{id}:{index}"), &part.common, mesh)?;
            }
        }
        Ok(())
    }

    /// An effect plug (FXF-020): each entry's effect on its joint at its offset.
    pub fn effect_plug(&mut self, asset: &str, gated: bool, joints: usize) -> Result<(), ExportError> {
        let plug = match read_bytes(self.resolver, asset)
            .and_then(|bytes| effect::plug::parse(asset, &bytes).map_err(|error| error.to_string()))
        {
            Ok(plug) => plug,
            Err(reason) => {
                self.skip("effect plug", asset, reason);
                return Ok(());
            }
        };
        for (index, entry) in plug.entry.iter().enumerate() {
            let EffectPlugEntry {
                effect,
                joint,
                offset,
                direction,
                scale,
                show: shown,
                period,
            } = entry;
            let joint = usize::from(*joint);
            let Some(&parent) = self.joints.get(joint).filter(|_| joint < joints) else {
                self.skip(
                    "effect plug entry",
                    asset,
                    format!("entry {index}: joint {joint} is outside the skeleton"),
                );
                continue;
            };
            let bundle = match bundle(self.resolver, effect) {
                Ok(bundle) => bundle,
                Err(reason) => {
                    self.skip("effect", effect, reason);
                    continue;
                }
            };
            let origin = json!({
                "kind": "effect_plug",
                "asset": asset,
                "entry": index,
                "joint": joint,
                "direction": numbers(direction),
                "scale": number(*scale),
                "show": show(*shown),
                "period": number(*period),
                "gated": gated,
            });
            self.effect_nodes(parent, effect, &bundle, *offset, &origin)?;
        }
        Ok(())
    }

    /// A plug's attached effect (FXR-080): effect table row `id`'s bundle on the plug's joint at the plug's position.
    pub fn attached_effect(
        &mut self,
        joint_node: usize,
        id: u32,
        at: [f32; 3],
        plug: &str,
    ) -> Result<(), ExportError> {
        match row_asset(self, id, BUNDLE_SUFFIX) {
            Ok((asset, EffectAsset::Bundle(bundle))) => {
                let origin = json!({ "kind": "plug_effect", "plug": plug, "effect_row": id });
                self.effect_nodes(joint_node, &asset, &bundle, at, &origin)
            }
            Ok((asset, _)) => {
                self.skip("plug effect", &asset, "not an effect bundle");
                Ok(())
            }
            Err(reason) => {
                self.skip("plug effect", plug, reason);
                Ok(())
            }
        }
    }

    /// A plug's glow (FXR-085): its layers under the plug's node, and its tails (see the [module](self)).
    pub fn glow(
        &mut self,
        plug_node: usize,
        slot: &str,
        id: u32,
        descriptor: &Plug,
    ) -> Result<(), ExportError> {
        let Some(mesh_id) = descriptor.effect_mesh.as_deref() else {
            return Ok(());
        };
        let (asset, glow) = match row_asset(self, id, GLOW_SUFFIX) {
            Ok((asset, EffectAsset::Glow(glow))) => (asset, glow),
            Ok((asset, _)) => {
                self.skip("glow", &asset, "not a glow");
                return Ok(());
            }
            Err(reason) => {
                self.skip("glow", mesh_id, reason);
                return Ok(());
            }
        };
        let skin = match bundle(self.resolver, &glow.effect) {
            Ok(skin) => skin,
            Err(reason) => {
                self.skip("glow", &glow.effect, reason);
                return Ok(());
            }
        };
        let Some(part) = skin.parts.get(usize::from(glow.skin_part)) else {
            self.skip(
                "glow",
                &asset,
                format!("the skin effect has no part {}", glow.skin_part),
            );
            return Ok(());
        };
        let frames = &part.common.frames;
        if frames.is_empty() {
            self.skip("glow", &asset, "the skin part has no frames: nothing is drawn");
            return Ok(());
        }
        let primitives = model_space_mesh(self.resolver, mesh_id)?;
        // FXR-085's n: the effect mesh's first vertex normal times its normal scale, in mesh space.
        let normal = primitives
            .iter()
            .find(|primitive| !primitive.positions.is_empty())
            .and_then(|primitive| {
                let normal = Vec3::from(*primitive.normals.as_ref()?.first()?);
                let scale = primitive
                    .normal_scales
                    .as_ref()
                    .and_then(|scales| scales.first().copied())
                    .unwrap_or(1.0);
                Some(normal * scale)
            })
            .unwrap_or(Vec3::ZERO);
        let mut written = Vec::new();
        for primitive in &primitives {
            written.push(self.write_geometry(&Geometry::rigid(primitive), mesh_id)?);
        }
        let blends = part.common.state & 1 != 0;
        let material_of = |texture: Option<String>| {
            let mut material = Material::default();
            material.texture = texture.map_or(TextureSource::None, TextureSource::Single);
            material.blend = if blends {
                Blend::Factors {
                    src: part.common.src_factor,
                    dst: part.common.dst_factor,
                }
            } else {
                Blend::Opaque
            };
            material.two_sided = true;
            material.lit = false;
            material
        };
        // Q-1860: a flipbook of up to 32 frames is one mesh per frame, shared by the layers; a longer one shows the
        // frame each layer starts on.
        let flipbook = frames.len() > 1 && frames.len() <= MAX_FLIPBOOK_FRAMES;
        let mut frame_meshes = Vec::new();
        if flipbook {
            for (frame, texture) in frames.iter().enumerate() {
                let name = format!("glow:{slot}:frame:{frame}");
                let material = self.material(&name, &material_of(texture.clone()), Some(Glowing::Effect))?;
                let primitives: Vec<_> = written
                    .iter()
                    .cloned()
                    .map(|written| (written, material))
                    .collect();
                frame_meshes.push(self.mesh(&name, &primitives));
            }
        }
        for (index, layer) in glow.layer.iter().enumerate() {
            let name = format!("glow:{slot}:{index}");
            let node = self.glb.node(&name);
            self.glb.child(plug_node, node);
            let offset = usize::from(layer.frame_offset);
            if flipbook {
                let timing = Flipbook {
                    count: frames.len(),
                    rate: part.common.frame_rate,
                    end: if part.common.frame_flags & 1 != 0 {
                        FlipbookEnd::Loop
                    } else {
                        FlipbookEnd::Vanish
                    },
                    offset,
                };
                let first = timing.shown(0.0);
                for (frame, &mesh) in frame_meshes.iter().enumerate() {
                    let shown = self.glb.node(&format!("{name}:frame:{frame}"));
                    self.glb.child(node, shown);
                    self.glb.set(shown, "mesh", json!(mesh));
                    let scale = if first == Some(frame) { 1.0 } else { 0.0 };
                    self.glb
                        .transform(shown, [0.0; 3], [0.0, 0.0, 0.0, 1.0], [scale; 3])?;
                    self.glb.set(
                        shown,
                        "extras",
                        json!({ "cs_frame": frame, "cs_frame_count": frames.len() }),
                    );
                    self.pulses.push(Pulse::Frame {
                        node: shown,
                        flipbook: timing,
                        frame,
                        shows: Shows::Scale,
                    });
                }
            } else {
                let frame = offset % frames.len();
                let material = self.material(
                    &name,
                    &material_of(frames.get(frame).cloned().flatten()),
                    Some(Glowing::Effect),
                )?;
                let primitives: Vec<_> = written
                    .iter()
                    .cloned()
                    .map(|written| (written, material))
                    .collect();
                let mesh = self.mesh(&name, &primitives);
                self.glb.set(node, "mesh", json!(mesh));
            }
            let push = f32::from(layer.push);
            let direction = (normal * push).to_array();
            let half = layer.yaw * 0.5;
            self.glb.transform(
                node,
                direction.map(|component| -component * glow.pulse.offset),
                [0.0, half.sin(), 0.0, half.cos()],
                [1.0; 3],
            )?;
            self.glb.set(
                node,
                "extras",
                json!({
                    "cs_glow": asset,
                    "cs_effect_mesh": mesh_id,
                    "cs_layer": index,
                    "cs_yaw": number(layer.yaw),
                    "cs_push": layer.push,
                    "cs_frame_offset": layer.frame_offset,
                    "cs_frames": frames,
                    "cs_frame_rate": number(part.common.frame_rate),
                    "cs_pulse": {
                        "amplitude": number(glow.pulse.amplitude),
                        "offset": number(glow.pulse.offset),
                        "rate": number(glow.pulse.rate),
                    },
                    "cs_jitter": { "steps": glow.jitter_steps, "step": number(glow.jitter_step) },
                    "cs_skin_blends": blends,
                    "cs_frames_shown": if flipbook { "each" } else { "first" },
                }),
            );
            if direction != [0.0; 3] && glow.pulse.amplitude != 0.0 && glow.pulse.rate > 0.0 {
                self.pulses.push(Pulse::Push {
                    node,
                    direction,
                    amplitude: glow.pulse.amplitude,
                    offset: glow.pulse.offset,
                    rate: glow.pulse.rate,
                });
            }
        }
        if let Some(tail) = glow.tail.effect.as_deref().filter(|_| glow.tail.count > 0) {
            match bundle(self.resolver, tail) {
                Ok(bundle) => {
                    let origin = json!({
                        "kind": "glow_tail",
                        "glow": asset,
                        "count": glow.tail.count,
                        "scale": number(glow.tail.scale),
                        "region_start": numbers(&glow.tail.region_start),
                        "region_steps": glow.tail.region_steps,
                        "region_step": numbers(&glow.tail.region_step),
                    });
                    self.effect_nodes(plug_node, tail, &bundle, [0.0; 3], &origin)?;
                }
                Err(reason) => self.skip("glow tail", tail, reason),
            }
        }
        Ok(())
    }
}
