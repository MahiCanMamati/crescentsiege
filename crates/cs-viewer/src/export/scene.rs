//! The dressed character as glTF nodes, meshes, one skin and its animations (ENG-166; see the [module](super)).

use std::collections::BTreeMap;

use cs_engine::assets::{ReleaseProfile, RuntimeProfile, read_kind};
use cs_engine::scene::mesh_node_matrix;
use cs_formats::character::plug::{self as format_plug, Plug, normalised_rotation};
use cs_formats::character::skeleton::normalize_rotation;
use cs_formats::character::timeline::{Sample, sample_channel};
use cs_formats::character::{ChannelPath, Clip, Skeleton, Timeline, part};
use cs_formats::mesh::{Indices, Material, MeshAsset, PrimitiveData, Target, TextureSource};
use cs_pack_core::{AssetId, AssetKind, Resolver};
use cs_profile::engine::items::Emissive;
use cs_world::items::outfit::OutfitPlug;
use glam::{Mat3, Mat4, Vec3};
use serde_json::{Value, json};

use super::ExportError;
use super::effects::{Pulse, Shows};
use super::glb::{Glb, View, number, numbers};
use super::material::Glowing;
use crate::dressing::{self, ClipSlot, Dressed};

/// A mesh's vertex data, ready to write.
#[derive(Debug, Default)]
pub(super) struct Geometry {
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    pub uv0: Option<Vec<[f32; 2]>>,
    pub uv1: Option<Vec<[f32; 2]>>,
    pub colours: Option<Vec<[f32; 4]>>,
    /// Joint and weight sets, four influences each.
    pub skin: Vec<InfluenceSet>,
    pub indices: Vec<u32>,
}

/// One `JOINTS_n` and `WEIGHTS_n` pair: four joints and their weights per vertex.
pub(super) type InfluenceSet = (Vec<[u16; 4]>, Vec<[f32; 4]>);

/// The accessors of a written [`Geometry`], as a primitive's `attributes` and `indices`.
#[derive(Debug, Clone)]
pub(super) struct Written {
    pub attributes: Value,
    pub indices: usize,
}

/// Builds the glTF document of one dressed character.
pub(super) struct Exporter<'a> {
    pub resolver: &'a Resolver,
    pub profile: &'a RuntimeProfile,
    cancelled: &'a dyn Fn() -> bool,
    pub glb: Glb,
    /// Each texture asset's image, and each (image, sampler) pair's texture.
    pub images: BTreeMap<String, Result<usize, String>>,
    pub textures: BTreeMap<(usize, usize), usize>,
    pub samplers: BTreeMap<[u32; 4], usize>,
    /// Each texture asset that is a texture sequence (TEX-030), and `None` for one that is not.
    pub sequences: BTreeMap<String, Option<cs_formats::texture::sequence::Sequence>>,
    /// The root node, which carries the character's scale.
    pub root: usize,
    /// The node whose world matrix is each joint's matrix (plugs and effects hang from it).
    pub joints: Vec<usize>,
    /// Per joint: the node its translation and scale channels drive, and the node its rotation channel drives.
    targets: Vec<(usize, usize)>,
    /// Whether some vertex is bound to the `cs:static` joint.
    needs_static: bool,
    /// The animated values beside the skeleton's (glow pushes, emissive pulses), written in every clip.
    pub pulses: Vec<Pulse>,
    /// The pieces the dressed character draws that the file leaves out, and why.
    pub skipped: Vec<Value>,
}

impl std::fmt::Debug for Exporter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exporter")
            .field("glb", &self.glb)
            .finish_non_exhaustive()
    }
}

/// A clip's length in seconds at speed 1, as the viewport reports it.
pub(super) fn clip_length(clip: &Clip) -> f32 {
    if clip.rate > 0.0 {
        (clip.end.max(clip.start) - clip.start) / clip.rate
    } else {
        0.0
    }
}

fn asset_error(asset: &str, error: impl std::fmt::Display) -> ExportError {
    ExportError::Asset {
        asset: asset.to_owned(),
        reason: error.to_string(),
    }
}

/// Reads asset `id` of `kind`.
pub(super) fn read(resolver: &Resolver, id: &str, kind: AssetKind) -> Result<Vec<u8>, ExportError> {
    let key: AssetId = id.parse().map_err(|error| asset_error(id, error))?;
    read_kind(resolver, &key, kind).map_err(|error| asset_error(id, error))
}

/// A mesh asset's first mesh in model space (MESH-004: its node matrix applied), each primitive at full detail.
pub(super) fn model_space_mesh(resolver: &Resolver, id: &str) -> Result<Vec<PrimitiveData>, ExportError> {
    let mesh = MeshAsset::from_slice(&read(resolver, id, AssetKind::Mesh)?)
        .map_err(|error| asset_error(id, error))?;
    let node = mesh_node_matrix(&mesh, 0).map_err(|error| asset_error(id, error))?;
    let first = mesh
        .meshes()
        .first()
        .ok_or_else(|| asset_error(id, "the mesh asset has no mesh"))?;
    Ok(first
        .primitives
        .iter()
        .map(|primitive| {
            let mut primitive = full_detail(primitive);
            if node != Mat4::IDENTITY {
                for position in &mut primitive.positions {
                    *position = node.transform_point3((*position).into()).into();
                }
                let normal_matrix = Mat3::from_mat4(node).inverse().transpose();
                for normal in primitive.normals.iter_mut().flatten() {
                    let length = Vec3::from(*normal).length();
                    *normal = ((normal_matrix * Vec3::from(*normal)).normalize_or_zero() * length).into();
                }
            }
            primitive
        })
        .collect())
}

/// `primitive` at full detail: a progressive mesh (stored at its lowest detail) refined to every triangle.
pub(super) fn full_detail(primitive: &PrimitiveData) -> PrimitiveData {
    let mut primitive = primitive.clone();
    if let Some(progressive) = &primitive.progressive {
        let mut full = progressive.lowest();
        full.apply(progressive, Target::Everything);
        primitive.indices = Indices::U32(full.active_indices().to_vec());
        primitive.progressive = None;
    }
    primitive
}

/// A triangle list's indices: the stored ones, or every vertex in order.
fn indices_of(indices: &Indices, vertices: usize) -> Vec<u32> {
    match indices {
        Indices::None => (0..vertices as u32).collect(),
        indices => indices.to_u32(),
    }
}

/// Unit normals: glTF needs `NORMAL` of length 1; a zero normal points along +Z.
fn unit_normals(normals: &[[f32; 3]]) -> Vec<[f32; 3]> {
    normals
        .iter()
        .map(|normal| {
            let normal = Vec3::from(*normal).normalize_or_zero();
            if normal == Vec3::ZERO {
                [0.0, 0.0, 1.0]
            } else {
                normal.into()
            }
        })
        .collect()
}

/// Vertex colours clamped to glTF's 0 to 1.
fn colours(colours: &[[f32; 4]]) -> Vec<[f32; 4]> {
    colours
        .iter()
        .map(|colour| colour.map(|value| value.clamp(0.0, 1.0)))
        .collect()
}

impl Geometry {
    /// A rigid mesh primitive's geometry.
    pub fn rigid(primitive: &PrimitiveData) -> Self {
        Self {
            positions: primitive.positions.clone(),
            normals: primitive.normals.as_deref().map(unit_normals),
            uv0: primitive.uv0.clone(),
            uv1: primitive.uv1.clone(),
            colours: primitive.colors.as_deref().map(colours),
            skin: Vec::new(),
            indices: indices_of(&primitive.indices, primitive.positions.len()),
        }
    }
}

/// One vertex's influences for glTF: weights above 0 on joints the skin has, a joint named twice summed, heaviest
/// first, scaled to sum to 1; a vertex with none is bound wholly to `static_joint`.
fn influences(
    primitive: &part::PartPrimitive,
    vertex: usize,
    joints: usize,
    static_joint: u16,
) -> Vec<(u16, f32)> {
    let mut summed: BTreeMap<u16, f64> = BTreeMap::new();
    for (joint, weight) in primitive.influences(vertex) {
        if weight > 0.0 && usize::from(joint) < joints {
            *summed.entry(joint).or_default() += f64::from(weight);
        }
    }
    let total: f64 = summed.values().sum();
    if !total.is_finite() || total <= 0.0 {
        return vec![(static_joint, 1.0)];
    }
    let mut list: Vec<(u16, f64)> = summed.into_iter().collect();
    list.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut out: Vec<(u16, f32)> = list
        .iter()
        .map(|&(joint, weight)| (joint, (weight / total) as f32))
        .collect();
    // The heaviest takes what rounding left, so the stored sum is 1 to within one rounding.
    let rest: f32 = out.iter().skip(1).map(|(_, weight)| weight).sum();
    if let Some(first) = out.first_mut() {
        first.1 = (1.0 - rest).max(0.0);
    }
    out
}

impl<'a> Exporter<'a> {
    pub fn new(resolver: &'a Resolver, profile: &'a RuntimeProfile, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            resolver,
            profile,
            cancelled,
            glb: Glb::default(),
            images: BTreeMap::new(),
            textures: BTreeMap::new(),
            samplers: BTreeMap::new(),
            sequences: BTreeMap::new(),
            root: 0,
            joints: Vec::new(),
            targets: Vec::new(),
            needs_static: false,
            pulses: Vec::new(),
            skipped: Vec::new(),
        }
    }

    pub fn check_cancelled(&self) -> Result<(), ExportError> {
        if (self.cancelled)() {
            Err(ExportError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Notes a piece the file leaves out.
    pub fn skip(&mut self, what: &str, asset: &str, reason: impl std::fmt::Display) {
        self.skipped
            .push(json!({ "what": what, "asset": asset, "reason": reason.to_string() }));
    }

    /// Writes the dressed character with the animations of `clips`.
    pub fn export(mut self, dressed: &Dressed, clips: &[ClipSlot]) -> Result<Vec<u8>, ExportError> {
        let skeleton = dressed.animation.skeleton();
        let scale = dressed.descriptor.scale;
        self.root = self.glb.node(&format!("character:{}", dressed.character));
        self.glb.roots.push(self.root);
        self.glb
            .transform(self.root, [0.0; 3], [0.0, 0.0, 0.0, 1.0], scale)?;
        self.armature(skeleton)?;
        let mut skinned = Vec::new();
        for chosen in &dressed.result.parts {
            self.check_cancelled()?;
            let default = dressed.outfit.default_parts.get(&chosen.slot);
            // ITM-087: a worn item's own part glows, not a default it falls back to.
            let emissive = dressed
                .outfit
                .worn_parts
                .get(&chosen.slot)
                .and_then(|worn| worn.emissive);
            if let Some(node) = self.part(
                &chosen.slot,
                chosen.asset.as_str(),
                default.map(String::as_str),
                emissive,
                skeleton,
            )? {
                skinned.push(node);
            }
        }
        for chosen in &dressed.result.plugs {
            self.check_cancelled()?;
            let Some(entry) = dressed.outfit.plugs.get(&chosen.slot) else {
                continue;
            };
            let default = dressed.outfit.default_plugs.get(&chosen.slot);
            self.plug(&chosen.slot, entry, default, skeleton)?;
        }
        for effect in &dressed.outfit.effect_plugs {
            self.check_cancelled()?;
            self.effect_plug(&effect.asset, effect.gated, skeleton.len())?;
        }
        self.skin(skeleton, &skinned)?;
        self.animations(dressed, clips)?;
        let extras = json!({
            "cs_character": dressed.character.as_str(),
            "cs_looks": dressed.result.looks,
            "cs_scale": numbers(&scale),
            "cs_skipped": self.skipped,
        });
        self.glb.finish(extras)
    }

    /// The joint nodes under the root (see the [module](super)).
    fn armature(&mut self, skeleton: &Skeleton) -> Result<(), ExportError> {
        for (index, joint) in skeleton.joints().iter().enumerate() {
            let name = joint.name.clone().unwrap_or_else(|| format!("joint{index}"));
            let parent = joint
                .parent
                .and_then(|parent| self.joints.get(parent).copied())
                .unwrap_or(self.root);
            let rest = joint.rest;
            let rotation = normalize_rotation(rest.rotation);
            let (outer, node) = if joint.scale_in_parent_space {
                let outer = self.glb.node(&format!("{name}:scale"));
                self.glb
                    .transform(outer, rest.translation, [0.0, 0.0, 0.0, 1.0], rest.scale)?;
                let node = self.glb.node(&name);
                self.glb.transform(node, [0.0; 3], rotation, [1.0; 3])?;
                self.glb.child(outer, node);
                (outer, node)
            } else {
                let node = self.glb.node(&name);
                self.glb.transform(node, rest.translation, rotation, rest.scale)?;
                (node, node)
            };
            self.glb.set(node, "extras", json!({ "cs_joint": index }));
            self.glb.child(parent, outer);
            self.joints.push(node);
            self.targets.push((outer, node));
        }
        Ok(())
    }

    /// Writes `geometry` and returns its primitive's attributes and indices.
    pub fn write_geometry(&mut self, geometry: &Geometry, what: &str) -> Result<Written, ExportError> {
        let mut attributes = serde_json::Map::new();
        let position = self
            .glb
            .floats(&geometry.positions, "VEC3", View::Vertex, true, what)?;
        attributes.insert("POSITION".into(), json!(position));
        if let Some(normals) = &geometry.normals {
            let normal = self.glb.floats(normals, "VEC3", View::Vertex, false, what)?;
            attributes.insert("NORMAL".into(), json!(normal));
        }
        for (key, uv) in [("TEXCOORD_0", &geometry.uv0), ("TEXCOORD_1", &geometry.uv1)] {
            if let Some(uv) = uv {
                let accessor = self.glb.floats(uv, "VEC2", View::Vertex, false, what)?;
                attributes.insert(key.into(), json!(accessor));
            }
        }
        if let Some(colours) = &geometry.colours {
            let colour = self.glb.floats(colours, "VEC4", View::Vertex, false, what)?;
            attributes.insert("COLOR_0".into(), json!(colour));
        }
        for (set, (joints, weights)) in geometry.skin.iter().enumerate() {
            let joints = self.glb.joints(joints);
            let weights = self.glb.floats(weights, "VEC4", View::Vertex, false, what)?;
            attributes.insert(format!("JOINTS_{set}"), json!(joints));
            attributes.insert(format!("WEIGHTS_{set}"), json!(weights));
        }
        let indices = self.glb.indices(&geometry.indices);
        Ok(Written {
            attributes: Value::Object(attributes),
            indices,
        })
    }

    /// A mesh of primitives, each written geometry with its material.
    pub fn mesh(&mut self, name: &str, primitives: &[(Written, usize)]) -> usize {
        let primitives: Vec<Value> = primitives
            .iter()
            .map(|(written, material)| {
                json!({
                    "attributes": written.attributes,
                    "indices": written.indices,
                    "material": material,
                    "mode": 4,
                })
            })
            .collect();
        self.glb
            .meshes
            .push(json!({ "name": name, "primitives": primitives }));
        self.glb.meshes.len() - 1
    }

    /// The part `asset` of `slot` (or the slot's default when it does not read, as the engine falls back), skinned;
    /// `None` when neither reads or it has no geometry.
    fn part(
        &mut self,
        slot: &str,
        asset: &str,
        default: Option<&str>,
        emissive: Option<Emissive>,
        skeleton: &Skeleton,
    ) -> Result<Option<usize>, ExportError> {
        let load = |id: &str| -> Result<part::PartData, ExportError> {
            part::read(&read(self.resolver, id, AssetKind::Part)?).map_err(|error| asset_error(id, error))
        };
        let (id, data) = match load(asset) {
            Ok(data) => (asset, data),
            Err(error) => match default.filter(|default| *default != asset) {
                Some(default) => {
                    self.skip(
                        "part",
                        asset,
                        format!("{error}; drawn with the slot's default {default}"),
                    );
                    match load(default) {
                        Ok(data) => (default, data),
                        Err(error) => {
                            self.skip("part", default, error);
                            return Ok(None);
                        }
                    }
                }
                None => {
                    self.skip("part", asset, error);
                    return Ok(None);
                }
            },
        };
        // CHR-020: the most detailed LOD drawn.
        let Some((lod, primitives)) = (0..part::LOD_COUNT).find_map(|lod| {
            let primitives: Vec<_> = cs_world::character_runtime::lod::part_primitives(&data, lod).collect();
            (!primitives.is_empty()).then_some((lod, primitives))
        }) else {
            self.skip("part", id, "the part has no geometry at any LOD");
            return Ok(None);
        };
        let static_joint = u16::try_from(skeleton.len()).map_err(|_| asset_error(id, "too many joints"))?;
        let name = format!("part:{slot}:{id}");
        let mut written = Vec::new();
        let mut flipbooks = Vec::new();
        for (index, primitive) in primitives.into_iter().enumerate() {
            let mut geometry = Geometry {
                positions: primitive.positions.clone(),
                normals: primitive.normals.as_deref().map(unit_normals),
                uv0: primitive.uv0.clone(),
                uv1: primitive.uv1.clone(),
                colours: primitive.colors.as_deref().map(colours),
                skin: Vec::new(),
                indices: indices_of(&primitive.indices, primitive.positions.len()),
            };
            let lists: Vec<Vec<(u16, f32)>> = (0..primitive.positions.len())
                .map(|vertex| influences(primitive, vertex, skeleton.len(), static_joint))
                .collect();
            self.needs_static |= lists
                .iter()
                .any(|list| list.iter().any(|&(joint, _)| joint == static_joint));
            let sets = lists
                .iter()
                .map(|list| list.len().div_ceil(4))
                .max()
                .unwrap_or(1)
                .max(1);
            for set in 0..sets {
                let (joints, weights) = lists
                    .iter()
                    .map(|list| {
                        let mut joints = [0u16; 4];
                        let mut weights = [0f32; 4];
                        let chosen = list.iter().skip(set * 4).take(4);
                        for ((slot, weight_slot), &(joint, weight)) in
                            joints.iter_mut().zip(weights.iter_mut()).zip(chosen)
                        {
                            *slot = joint;
                            *weight_slot = weight;
                        }
                        (joints, weights)
                    })
                    .unzip();
                geometry.skin.push((joints, weights));
            }
            let material = data
                .materials
                .get(primitive.material)
                .ok_or_else(|| asset_error(id, format!("primitive {index} has no material")))?;
            let glowing = emissive.filter(|_| id == asset).map(Glowing::Item);
            let geometry = self.write_geometry(&geometry, id)?;
            let material_name = format!("{name}:{index}");
            if let Some((flipbook, materials)) = self.frame_materials(&material_name, material, glowing)? {
                flipbooks.push((index, geometry, flipbook, materials));
            } else {
                let material = self.material(&material_name, material, glowing)?;
                written.push((geometry, material));
            }
        }
        let node = self.glb.node(&name);
        if !written.is_empty() {
            let mesh = self.mesh(&name, &written);
            self.glb.set(node, "mesh", json!(mesh));
            self.glb.set(node, "skin", json!(0));
        }
        self.glb.set(
            node,
            "extras",
            json!({ "cs_slot": slot, "cs_asset": id, "cs_lod": lod }),
        );
        self.glb.roots.push(node);
        // Q-1861: a primitive whose material flips 2 to 32 frames is one skinned mesh per frame, each on its own root
        // node (glTF ignores a skinned mesh node's transform), shown in turn by its `KHR_node_visibility`.
        for (index, geometry, flipbook, materials) in flipbooks {
            let first = flipbook.shown(0.0);
            let count = materials.len();
            for (frame, material) in materials.into_iter().enumerate() {
                let frame_name = format!("{name}:{index}:frame:{frame}");
                let mesh = self.mesh(&frame_name, &[(geometry.clone(), material)]);
                let shown = self.glb.node(&frame_name);
                self.glb.set(shown, "mesh", json!(mesh));
                self.glb.set(shown, "skin", json!(0));
                self.glb.set(
                    shown,
                    "extensions",
                    json!({ "KHR_node_visibility": { "visible": first == Some(frame) } }),
                );
                self.glb.set(
                    shown,
                    "extras",
                    json!({
                        "cs_slot": slot,
                        "cs_asset": id,
                        "cs_lod": lod,
                        "cs_primitive": index,
                        "cs_frame": frame,
                        "cs_frame_count": count,
                    }),
                );
                self.glb.roots.push(shown);
                self.pulses.push(Pulse::Frame {
                    node: shown,
                    flipbook,
                    frame,
                    shows: Shows::Visibility,
                });
            }
            self.glb.use_extension("KHR_node_visibility");
        }
        Ok(Some(node))
    }

    /// `written` on rigid node `node` (named `name`) with `material`, or, when the material flips 2 to 32 frames
    /// (Q-1861), one mesh per frame on children `<name>:frame:<k>` shown in turn by STEP scale keys, as a glow's.
    fn rigid_mesh(
        &mut self,
        node: usize,
        name: &str,
        written: &[Written],
        material: &Material,
        glowing: Option<Glowing>,
    ) -> Result<(), ExportError> {
        let Some((flipbook, materials)) = self.frame_materials(name, material, glowing)? else {
            let material = self.material(name, material, glowing)?;
            let primitives: Vec<_> = written
                .iter()
                .cloned()
                .map(|written| (written, material))
                .collect();
            let mesh = self.mesh(name, &primitives);
            self.glb.set(node, "mesh", json!(mesh));
            return Ok(());
        };
        let first = flipbook.shown(0.0);
        let count = materials.len();
        for (frame, material) in materials.into_iter().enumerate() {
            let frame_name = format!("{name}:frame:{frame}");
            let primitives: Vec<_> = written
                .iter()
                .cloned()
                .map(|written| (written, material))
                .collect();
            let mesh = self.mesh(&frame_name, &primitives);
            let shown = self.glb.node(&frame_name);
            self.glb.child(node, shown);
            self.glb.set(shown, "mesh", json!(mesh));
            let scale = if first == Some(frame) { 1.0 } else { 0.0 };
            self.glb
                .transform(shown, [0.0; 3], [0.0, 0.0, 0.0, 1.0], [scale; 3])?;
            self.glb.set(
                shown,
                "extras",
                json!({ "cs_frame": frame, "cs_frame_count": count }),
            );
            self.pulses.push(Pulse::Frame {
                node: shown,
                flipbook,
                frame,
                shows: Shows::Scale,
            });
        }
        Ok(())
    }

    /// The plug of `slot` (or the slot's default when it does not read) on its joint's node, with its glow and its
    /// attached effect.
    fn plug(
        &mut self,
        slot: &str,
        entry: &OutfitPlug,
        default: Option<&OutfitPlug>,
        skeleton: &Skeleton,
    ) -> Result<(), ExportError> {
        let load = |id: &str| -> Result<Plug, ExportError> {
            format_plug::parse(&read(self.resolver, id, AssetKind::Plug)?)
                .map_err(|error| asset_error(id, error))
        };
        let (entry, descriptor) = match load(&entry.asset) {
            Ok(descriptor) => (entry, descriptor),
            Err(error) => match default.filter(|default| default.asset != entry.asset) {
                Some(default) => {
                    self.skip(
                        "plug",
                        &entry.asset,
                        format!("{error}; drawn with the slot's default"),
                    );
                    match load(&default.asset) {
                        Ok(descriptor) => (default, descriptor),
                        Err(error) => {
                            self.skip("plug", &default.asset, error);
                            return Ok(());
                        }
                    }
                }
                None => {
                    self.skip("plug", &entry.asset, error);
                    return Ok(());
                }
            },
        };
        let id = entry.asset.as_str();
        // CHR-030, ITM-075: the joint the looks row or the plug names, and the looks row's height factor.
        let (joint, descriptor) = match entry.resolve(&descriptor, skeleton) {
            Ok(resolved) => resolved,
            Err(problem) => {
                self.skip("plug", id, format!("its joint does not resolve: {problem:?}"));
                return Ok(());
            }
        };
        let Some(&joint_node) = self.joints.get(joint) else {
            self.skip("plug", id, format!("joint {joint} is outside the skeleton"));
            return Ok(());
        };
        let kind = if descriptor.cloak.is_some() {
            "cloak"
        } else {
            "plug"
        };
        let name = format!("{kind}:{slot}:{id}");
        let node = self.glb.node(&name);
        self.glb.child(joint_node, node);
        let [sx, sy, sz] = descriptor.scale;
        let [ox, oy, oz] = descriptor.offset;
        self.glb.transform(
            node,
            [ox * sx, oy * sy, oz * sz],
            normalised_rotation(descriptor.rotation),
            descriptor.scale,
        )?;
        self.glb.set(
            node,
            "extras",
            json!({ "cs_slot": slot, "cs_asset": id, "cs_joint": joint }),
        );
        let mut material = descriptor.material.clone();
        // ITM-087: a hand plug dressed by a worn item glows; a cloak does not (the back slot takes no row).
        let emissive = entry.emissive;
        if let Some(cloak) = &descriptor.cloak {
            material.two_sided = cloak.render.two_sided;
            material.address = Some(cloak.render.address);
            if let Some(base) = entry.cloak.as_ref().and_then(|cloak| cloak.base.as_ref()) {
                material.texture = TextureSource::Single(base.clone());
            }
            let geometry = self.cloak_geometry(id, &descriptor)?;
            let written = self.write_geometry(&geometry, id)?;
            self.rigid_mesh(node, &name, &[written], &material, None)?;
        } else if let Some(mesh_id) = &descriptor.mesh {
            let primitives = model_space_mesh(self.resolver, mesh_id)?;
            let mut written = Vec::new();
            for primitive in &primitives {
                written.push(self.write_geometry(&Geometry::rigid(primitive), mesh_id)?);
            }
            self.rigid_mesh(node, &name, &written, &material, emissive.map(Glowing::Item))?;
        }
        if let Some(glow) = entry.glow_effect(&descriptor) {
            self.glow(node, slot, glow.get(), &descriptor)?;
        }
        if let Some(effect) = entry.attached_effect {
            // FXR-080: the effect hangs at the plug's position on its joint.
            let matrix = Mat4::from_cols_array(&descriptor.matrix());
            let at = matrix.w_axis.truncate().to_array();
            self.attached_effect(joint_node, effect.get(), at, id)?;
        }
        Ok(())
    }

    /// A cloak's grid in its rest shape (CHR-040): model-space positions, quads over the most detailed LOD's rows and
    /// columns (the whole grid when that LOD has none), wound as the engine draws them.
    fn cloak_geometry(&mut self, id: &str, descriptor: &Plug) -> Result<Geometry, ExportError> {
        let Some(cloak) = &descriptor.cloak else {
            return Err(asset_error(id, "the plug is not a cloak"));
        };
        let primitives = model_space_mesh(self.resolver, &cloak.grid)?;
        let [grid] = primitives.as_slice() else {
            return Err(asset_error(&cloak.grid, "a cloak grid has one primitive"));
        };
        let count = (cloak.columns * cloak.rows) as usize;
        if grid.positions.len() != count {
            return Err(asset_error(
                &cloak.grid,
                "the grid does not match the cloak's columns and rows",
            ));
        }
        let (columns, rows): (Vec<u32>, Vec<u32>) = match cloak.lod_grids.iter().flatten().next() {
            Some(lod) => (lod.columns.clone(), lod.rows.clone()),
            None => ((0..cloak.columns).collect(), (0..cloak.rows).collect()),
        };
        let mut indices = Vec::new();
        for (bottom, top) in rows.iter().zip(rows.iter().skip(1)) {
            for (left, right) in columns.iter().zip(columns.iter().skip(1)) {
                let a = bottom * cloak.columns + left;
                let b = bottom * cloak.columns + right;
                let c = top * cloak.columns + left;
                let d = top * cloak.columns + right;
                indices.extend([a, b, c, b, d, c]);
            }
        }
        let mut geometry = Geometry::rigid(grid);
        geometry.colours = None;
        geometry.indices = indices;
        Ok(geometry)
    }

    /// The skin over the joint nodes (and `cs:static` when a vertex needs it), with the skeleton's inverse bind
    /// matrices as stored (CHR-002).
    fn skin(&mut self, skeleton: &Skeleton, skinned: &[usize]) -> Result<(), ExportError> {
        if skinned.is_empty() {
            return Ok(());
        }
        let mut joints = self.joints.clone();
        let mut matrices: Vec<[f32; 16]> = skeleton.joints().iter().map(|joint| joint.inverse_bind).collect();
        if self.needs_static {
            let node = self.glb.node("cs:static");
            self.glb.child(self.root, node);
            joints.push(node);
            matrices.push(Mat4::IDENTITY.to_cols_array());
        }
        let inverse_bind =
            self.glb
                .floats(&matrices, "MAT4", View::Other, false, "the inverse bind matrices")?;
        self.glb.skins.push(json!({
            "name": "armature",
            "joints": joints,
            "inverseBindMatrices": inverse_bind,
            "skeleton": self.root,
        }));
        Ok(())
    }

    /// One animation per clip slot (see the [module](super)).
    fn animations(&mut self, dressed: &Dressed, clips: &[ClipSlot]) -> Result<(), ExportError> {
        if clips.is_empty() {
            return Ok(());
        }
        let descriptor = &dressed.descriptor;
        let timeline =
            Timeline::from_slice(&read(self.resolver, &descriptor.timeline, AssetKind::Animation)?)
                .map_err(|error| asset_error(&descriptor.timeline, error))?;
        let table = dressing::read_clips(self.resolver, descriptor)?;
        let skeleton = dressed.animation.skeleton();
        for slot in clips {
            self.check_cancelled()?;
            let clip = table
                .get(slot.clip)
                .ok_or_else(|| ExportError::UnknownClip(slot.name.clone()))?;
            let length = clip_length(clip);
            let mut channels = Vec::new();
            let mut samplers = Vec::new();
            for (joint, (outer, inner)) in self.targets.clone().into_iter().enumerate() {
                let Some(timeline_node) = skeleton.joint_node(joint) else {
                    continue;
                };
                let rest = skeleton
                    .joints()
                    .get(joint)
                    .map(|joint| joint.rest)
                    .unwrap_or_default();
                for path in [
                    ChannelPath::Translation,
                    ChannelPath::Rotation,
                    ChannelPath::Scale,
                ] {
                    let Some(channel) = timeline.channel(timeline_node as usize, path) else {
                        continue;
                    };
                    let (times, values) = clip_keys(&timeline, channel, clip, rest_value(&rest, path));
                    let (node, name, kind) = match path {
                        ChannelPath::Translation => (outer, "translation", "VEC3"),
                        ChannelPath::Rotation => (inner, "rotation", "VEC4"),
                        ChannelPath::Scale => (outer, "scale", "VEC3"),
                    };
                    let sampler = self.sampler(&times, &values, kind, &slot.name, "LINEAR")?;
                    samplers.push(sampler);
                    channels.push(json!({
                        "sampler": samplers.len() - 1,
                        "target": { "node": node, "path": name },
                    }));
                }
            }
            for pulse in self.pulses.clone() {
                let (times, values, target) = pulse.keys(length);
                let kind = match values.first().map(Vec::len) {
                    _ if pulse.boolean() => "BOOLEAN",
                    Some(4) => "VEC4",
                    Some(2) => "VEC2",
                    _ => "VEC3",
                };
                let sampler = self.sampler(&times, &values, kind, &slot.name, pulse.interpolation())?;
                samplers.push(sampler);
                channels.push(json!({ "sampler": samplers.len() - 1, "target": target }));
                if pulse.uses_pointer() {
                    self.glb.use_extension("KHR_animation_pointer");
                }
            }
            if channels.is_empty() {
                // A clip that moves nothing still lasts its length: the first joint holds its rest rotation.
                if let (Some(&(_, inner)), Some(joint)) = (self.targets.first(), skeleton.joints().first()) {
                    let rest = rest_value(&joint.rest, ChannelPath::Rotation);
                    let times = if length > 0.0 {
                        vec![0.0, length]
                    } else {
                        vec![0.0]
                    };
                    let values = vec![rest; times.len()];
                    samplers.push(self.sampler(&times, &values, "VEC4", &slot.name, "LINEAR")?);
                    channels.push(json!({ "sampler": 0, "target": { "node": inner, "path": "rotation" } }));
                }
            }
            self.glb.animations.push(json!({
                "name": slot.name,
                "channels": channels,
                "samplers": samplers,
                "extras": {
                    "cs_clip": clip.name,
                    "cs_clip_index": slot.clip,
                    "cs_length": number(length),
                    "cs_frames": numbers(&[clip.start, clip.end]),
                    "cs_rate": number(clip.rate),
                },
            }));
        }
        Ok(())
    }

    /// A sampler over `times` (seconds) and `values` of `kind` (`BOOLEAN` for a boolean's unsigned bytes, each value
    /// true unless 0), with `interpolation` (`LINEAR` or `STEP`).
    fn sampler(
        &mut self,
        times: &[f32],
        values: &[Vec<f32>],
        kind: &str,
        clip: &str,
        interpolation: &str,
    ) -> Result<Value, ExportError> {
        let what = format!("the animation {clip}");
        let times: Vec<[f32; 1]> = times.iter().map(|&time| [time]).collect();
        let input = self.glb.floats(&times, "SCALAR", View::Other, true, &what)?;
        let output = match kind {
            "BOOLEAN" => {
                let values: Vec<bool> = values.iter().map(|value| value.first() != Some(&0.0)).collect();
                self.glb.booleans(&values)
            }
            "VEC4" => {
                let values: Vec<[f32; 4]> = values.iter().map(|value| fixed(value)).collect();
                self.glb.floats(&values, kind, View::Other, false, &what)?
            }
            "VEC2" => {
                let values: Vec<[f32; 2]> = values.iter().map(|value| fixed(value)).collect();
                self.glb.floats(&values, kind, View::Other, false, &what)?
            }
            _ => {
                let values: Vec<[f32; 3]> = values.iter().map(|value| fixed(value)).collect();
                self.glb.floats(&values, kind, View::Other, false, &what)?
            }
        };
        Ok(json!({ "input": input, "output": output, "interpolation": interpolation }))
    }
}

/// The first `N` values of `value`, zero-filled.
fn fixed<const N: usize>(value: &[f32]) -> [f32; N] {
    let mut out = [0.0; N];
    for (out, value) in out.iter_mut().zip(value) {
        *out = *value;
    }
    out
}

/// The rest pose's value of a joint's component, a rotation normalised.
fn rest_value(rest: &cs_formats::character::JointTransform, path: ChannelPath) -> Vec<f32> {
    match path {
        ChannelPath::Translation => rest.translation.to_vec(),
        ChannelPath::Rotation => normalize_rotation(rest.rotation).to_vec(),
        ChannelPath::Scale => rest.scale.to_vec(),
    }
}

/// How long before a channel's first key the file holds the rest value (Q-1860), in seconds.
pub(super) const HOLD_BEFORE_FIRST_KEY: f32 = 1e-3;

/// A channel's keys over `clip` (CHR-011, CHR-012): the clip's first frame, each key strictly inside the clip, and its
/// last frame, at seconds from the clip's start at speed 1, each sampled as the engine samples it (a component before
/// its channel's first key keeps its rest value). A channel whose first key is after the clip's start (and not after
/// its end) holds its rest value until [`HOLD_BEFORE_FIRST_KEY`] before that key (Q-1860), so the file holds and then
/// moves as the engine does; when the key is under that long after the start, the rest value at 0 is the only hold.
/// Rotations are unit quaternions, each on the shortest arc from the one before.
fn clip_keys(
    timeline: &Timeline,
    channel: &cs_formats::character::Channel,
    clip: &Clip,
    rest: Vec<f32>,
) -> (Vec<f32>, Vec<Vec<f32>>) {
    let rate = f64::from(timeline.frame_rate());
    let start = f64::from(clip.start);
    let end = f64::from(clip.end.max(clip.start));
    let mut key_frames = channel
        .times
        .iter()
        .enumerate()
        .map(|(index, &time)| match channel.keys_per_second {
            Some(kps) => index as f64 * rate / f64::from(kps),
            None => f64::from(time) * rate,
        })
        .peekable();
    // The first key, when the clip starts before it and reaches it.
    let first_key = key_frames
        .peek()
        .copied()
        .filter(|&first| first > start && first <= end);
    let mut frames = vec![start];
    frames.extend(key_frames.filter(|&frame| frame > start && frame < end));
    if end > start && clip.rate > 0.0 {
        frames.push(end);
    }
    let speed = f64::from(clip.rate);
    let mut times: Vec<f32> = Vec::with_capacity(frames.len() + 1);
    let mut values: Vec<Vec<f32>> = Vec::with_capacity(frames.len() + 1);
    let mut push = |time: f32, mut value: Vec<f32>| {
        if channel.path() == ChannelPath::Rotation
            && let Some(previous) = values.last()
            && previous.iter().zip(&value).map(|(a, b)| a * b).sum::<f32>() < 0.0
        {
            value.iter_mut().for_each(|component| *component = -*component);
        }
        times.push(time);
        values.push(value);
    };
    let mut last: Option<f32> = None;
    for frame in frames {
        let time = if speed > 0.0 {
            ((frame - start) / speed) as f32
        } else {
            0.0
        };
        if last.is_some_and(|last| time <= last) {
            continue;
        }
        if first_key == Some(frame) {
            let hold = time - HOLD_BEFORE_FIRST_KEY;
            if last.is_some_and(|last| hold > last) {
                push(hold, rest.clone());
            }
        }
        let value = match sample_channel(channel, timeline.frame_rate(), frame as f32) {
            Some(Sample::Translation(value) | Sample::Scale(value)) => value.to_vec(),
            Some(Sample::Rotation(value)) => normalize_rotation(value).to_vec(),
            None => rest.clone(),
        };
        push(time, value);
        last = Some(time);
    }
    (times, values)
}

/// The resolver as a profile source, for the effect tables and assets.
pub(super) fn source(resolver: &Resolver) -> ReleaseProfile<'_> {
    ReleaseProfile(resolver)
}
