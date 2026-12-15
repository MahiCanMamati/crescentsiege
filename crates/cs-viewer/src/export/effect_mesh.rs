//! Effect mesh parts (FXR-050 to FXR-054) in the exported file (ENG-166): the part's shape under its `fx:` node.
//!
//! The engine draws shape part k at `part × root(frame) × T(pivot_k)`. Under `fx:<effect>:<part>` the file has
//! `fx:<effect>:<part>:scale` (the part's base scale), then `fx:<effect>:<part>:root` (the shape's root transform with
//! the part's offset as its translation, FXR-051), then `fx:<effect>:<part>:shape:<k>` at the shape part's pivot
//! with its full-detail mesh, as an emissive, two-sided `BLEND` material whose `cs_blend` is how the effect part
//! blends (`"add"`, `"alpha"` or `"none"`, see [`super::effects`]). Every clip's animation samples the root
//! animation at the shape frames the part's clock reaches over the clip's length (`shape_rate` frames a second,
//! looping or holding the last frame), and a UV scroll moves the material's texture
//! offsets (`KHR_texture_transform`) through `KHR_animation_pointer`, the part's clock starting at the clip's start.
//! A shape part whose material flips 2 to 32 frame textures (Q-1860) has one mesh per frame on children
//! `fx:<effect>:<part>:shape:<k>:frame:<f>`, shown in turn by `STEP` scale keys at the effect part's frame rate
//! (FXR-050, FXR-052; looping with `loop_frames`); a longer flipbook shows its first frame. The part's motion, spin,
//! growth and camera facing are in the `fx:` node's `extras` only.

use std::sync::Arc;

use cs_formats::effect::{MeshPart, PartCommon};
use cs_formats::mesh::{Blend, TextureSource};
use cs_formats::shape::{ShapeAsset, Transform};
use cs_pack_core::{AssetId, AssetKind};
use glam::Quat;
use serde_json::{Value, json};

use super::ExportError;
use super::effects::{Flipbook, FlipbookEnd, MAX_FLIPBOOK_FRAMES, Pulse, RootPath, Shows};
use super::material::Glowing;
use super::scene::{Exporter, Geometry, full_detail};

/// The shape frame a mesh part shows `clock` seconds after it started (FXR-051): `clock × rate`, then past the last
/// frame either looped (flag 1) or held.
pub(super) fn shape_frame(clock: f32, count: f32, rate: f32, loops: bool) -> f32 {
    if count <= 1.0 {
        return 0.0;
    }
    let frame = clock * rate;
    if frame <= count - 1.0 {
        frame
    } else if loops {
        frame - ((frame + 1.0) / count).floor() * count
    } else {
        count - 1.0
    }
}

/// A shape's root transform, animated from `bind`, as a mesh part samples it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RootMotion {
    pub shape: Arc<ShapeAsset>,
    pub bind: Transform,
    pub rate: f32,
    pub loops: bool,
}

impl RootMotion {
    fn count(&self) -> f32 {
        self.shape
            .animation()
            .map_or(0.0, |animation| animation.effect_frame_count())
    }

    /// The root transform `clock` seconds after the part started.
    pub fn at(&self, clock: f32) -> Transform {
        let frame = shape_frame(clock, self.count(), self.rate, self.loops);
        self.shape.animation().map_or(self.bind, |animation| {
            animation.sample_effect_frame(self.bind, frame)
        })
    }

    /// Whether the root moves at all.
    fn moves(&self) -> bool {
        self.shape.animation().is_some() && self.count() > 1.0 && self.rate != 0.0
    }

    /// Key times over `0..=length`: each whole shape frame, and just after each loop's jump back.
    pub fn times(&self, length: f32) -> Vec<f32> {
        let count = self.count();
        let rate = self.rate.abs();
        let gap = 1e-3 / rate;
        let last = (length * rate).ceil().min(100_000.0) as u32;
        let mut times = Vec::new();
        for k in 0..=last {
            let time = k as f32 / rate;
            times.push(time);
            // The loop jumps back after frames count − 1, 2·count − 1, ...
            if self.loops && k + 1 >= count as u32 && (k + 1) % (count as u32).max(1) == 0 {
                times.push(time + gap);
            }
        }
        times.retain(|&time| time < length);
        times.push(length);
        times.dedup();
        times
    }
}

fn unit(rotation: [f32; 4]) -> [f32; 4] {
    Quat::from_array(rotation).normalize().to_array()
}

impl Exporter<'_> {
    /// The shape of mesh part `part` (of effect part node `fx`, named `name`) under that node, with its root motion
    /// and UV scroll in every clip. A shape that does not read is skipped with its reason.
    pub(super) fn effect_mesh(
        &mut self,
        fx: usize,
        name: &str,
        common: &PartCommon,
        part: &MeshPart,
    ) -> Result<(), ExportError> {
        let shape = part
            .shape
            .parse::<AssetId>()
            .map_err(|error| error.to_string())
            .and_then(|key| {
                cs_engine::assets::read_kind(self.resolver, &key, AssetKind::Mesh)
                    .map_err(|error| error.to_string())
            })
            .and_then(|bytes| ShapeAsset::from_slice(&bytes).map_err(|error| error.to_string()));
        let shape = match shape {
            Ok(shape) => Arc::new(shape),
            Err(reason) => {
                self.skip("effect mesh", &part.shape, reason);
                return Ok(());
            }
        };
        self.check_cancelled()?;

        let scale = self.glb.node(&format!("{name}:scale"));
        self.glb.child(fx, scale);
        self.glb
            .transform(scale, [0.0; 3], [0.0, 0.0, 0.0, 1.0], part.base_scale)?;
        let root = self.glb.node(&format!("{name}:root"));
        self.glb.child(scale, root);
        let motion = RootMotion {
            shape: Arc::clone(&shape),
            bind: Transform {
                translation: common.offset,
                ..shape.bind_transform()
            },
            rate: part.shape_rate,
            loops: part.flags & 1 != 0,
        };
        let rest = motion.at(0.0);
        self.glb
            .transform(root, rest.translation, unit(rest.rotation), rest.scale)?;
        if motion.moves() {
            for path in [RootPath::Translation, RootPath::Rotation, RootPath::Scale] {
                self.pulses.push(Pulse::Root {
                    node: root,
                    path,
                    motion: motion.clone(),
                });
            }
        }

        let blends = common.state & 1 != 0;
        let asset = shape.mesh_asset();
        for (index, shape_part) in shape.parts().iter().enumerate() {
            self.check_cancelled()?;
            let what = format!("{name}:shape:{index}");
            let Some(mesh) = asset.meshes().get(shape_part.mesh) else {
                self.skip(
                    "effect mesh part",
                    &part.shape,
                    format!("part {index} has no mesh"),
                );
                continue;
            };
            let mut material = asset
                .materials()
                .get(shape_part.material)
                .cloned()
                .unwrap_or_default();
            material.blend = if blends {
                Blend::Factors {
                    src: common.src_factor,
                    dst: common.dst_factor,
                }
            } else {
                Blend::Opaque
            };
            material.lit = false;
            let frames = match &material.texture {
                TextureSource::Frames { frames, .. } => frames.clone(),
                _ => Vec::new(),
            };
            let mut written = Vec::new();
            for primitive in &mesh.primitives {
                let primitive = full_detail(primitive);
                written.push(self.write_geometry(&Geometry::rigid(&primitive), &what)?);
            }
            let node = self.glb.node(&what);
            self.glb.child(root, node);
            self.glb
                .transform(node, shape_part.pivot, [0.0, 0.0, 0.0, 1.0], [1.0; 3])?;
            self.glb.set(
                node,
                "extras",
                json!({ "cs_shape": part.shape, "cs_shape_part": index }),
            );
            if frames.len() > 1 && frames.len() <= MAX_FLIPBOOK_FRAMES {
                // Q-1860: one mesh per frame texture under the shape part's node, shown in turn on the part's clock
                // (FXR-050's flip-book, `frame_rate` frames a second).
                let timing = Flipbook {
                    count: frames.len(),
                    rate: common.frame_rate,
                    end: if common.frame_flags & 1 != 0 {
                        FlipbookEnd::Loop
                    } else {
                        FlipbookEnd::Vanish
                    },
                    offset: 0,
                };
                let first = timing.shown(0.0);
                for (frame, texture) in frames.iter().enumerate() {
                    let name = format!("{what}:frame:{frame}");
                    let mut single = material.clone();
                    single.texture = texture.clone().map_or(TextureSource::None, TextureSource::Single);
                    let single = self.material(&name, &single, Some(Glowing::Effect))?;
                    if part.uv_scroll != [0.0, 0.0] {
                        self.scroll(single, part.uv_scroll);
                    }
                    let primitives: Vec<_> =
                        written.iter().cloned().map(|written| (written, single)).collect();
                    let mesh = self.mesh(&name, &primitives);
                    let shown = self.glb.node(&name);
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
                continue;
            }
            let material = self.material(&what, &material, Some(Glowing::Effect))?;
            if frames.len() > 1
                && let Some(Value::Object(extras)) = self
                    .glb
                    .materials
                    .get_mut(material)
                    .and_then(|material| material.get_mut("extras"))
            {
                extras.insert("cs_frames_shown".into(), json!("first"));
            }
            if part.uv_scroll != [0.0, 0.0] {
                self.scroll(material, part.uv_scroll);
            }
            let primitives: Vec<_> = written.into_iter().map(|written| (written, material)).collect();
            let mesh = self.mesh(&what, &primitives);
            self.glb.set(node, "mesh", json!(mesh));
        }
        Ok(())
    }

    /// Gives material `material`'s textures a `KHR_texture_transform` offset that `scroll` (texture units a second)
    /// moves in every clip.
    fn scroll(&mut self, material: usize, scroll: [f32; 2]) {
        let Some(Value::Object(out)) = self.glb.materials.get_mut(material) else {
            return;
        };
        let mut pointers = Vec::new();
        for path in ["pbrMetallicRoughness/baseColorTexture", "emissiveTexture"] {
            let info = path
                .split('/')
                .try_fold(&mut *out, |object, key| object.get_mut(key)?.as_object_mut());
            if let Some(info) = info {
                info.insert(
                    "extensions".into(),
                    json!({ "KHR_texture_transform": { "offset": [0.0, 0.0] } }),
                );
                pointers.push(format!(
                    "/materials/{material}/{path}/extensions/KHR_texture_transform/offset"
                ));
            }
        }
        if !pointers.is_empty() {
            self.glb.use_extension("KHR_texture_transform");
        }
        for pointer in pointers {
            self.pulses.push(Pulse::Scroll { pointer, scroll });
        }
    }
}
