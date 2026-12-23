//! Classic materials (MESH-020) as glTF metallic-roughness materials (ENG-166; see the [module](super)).

use cs_formats::mesh::{
    Address, AlphaTest, Blend, BlendFactor, Comparison, Filter, Material, MipFilter, TextureSource,
};
use cs_formats::texture::sequence::{LoopMode, Sequence};
use cs_profile::engine::items::{Emissive, EmissiveMode};
use serde_json::{Map, Value, json};

use super::ExportError;
use super::effects::{Flipbook, FlipbookEnd, MAX_FLIPBOOK_FRAMES, Pulse};
use super::glb::numbers;
use super::scene::Exporter;
use super::texture::{self, Coverage};

const NEAREST: u32 = 9728;
const LINEAR: u32 = 9729;
const NEAREST_MIPMAP_NEAREST: u32 = 9984;
const LINEAR_MIPMAP_NEAREST: u32 = 9985;
const NEAREST_MIPMAP_LINEAR: u32 = 9986;
const LINEAR_MIPMAP_LINEAR: u32 = 9987;
const REPEAT: u32 = 10497;
const CLAMP_TO_EDGE: u32 = 33071;
const MIRRORED_REPEAT: u32 = 33648;

/// How a material glows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Glowing {
    /// A worn item's emissive row (ITM-087): the emissive colour is 1 (`steady`) or the entity's pulse.
    Item(Emissive),
    /// A glow or effect mesh (FXR-085): emissive, alpha-blended and two-sided, with `cs_blend` always written.
    Effect,
}

/// The first texture of a material's first stage.
fn first_texture(material: &Material) -> Option<&str> {
    match &material.texture {
        TextureSource::None => None,
        TextureSource::Single(id) => Some(id),
        TextureSource::Frames { frames, .. } => frames.iter().flatten().next().map(String::as_str),
    }
}

/// The glTF `alphaCutoff` of an alpha test `greater` than `reference` (Q-1860): (r + 0.5) ÷ 255, r the highest 8-bit
/// alpha a that fails the engine's test a ÷ 255 > `reference` (both 32-bit floats, as the GPU compares them), so that
/// under glTF's `alpha >= cutoff` an 8-bit alpha passes in the file exactly when it passes in the engine. 0 when every
/// alpha passes; 255.5 ÷ 255 when none does.
pub(super) fn mask_cutoff(reference: f32) -> f64 {
    let first_passing = (0..=255u8).find(|&alpha| f32::from(alpha) / 255.0 > reference);
    first_passing.map_or(255.5 / 255.0, |alpha| (f64::from(alpha) - 0.5).max(0.0) / 255.0)
}

/// The glTF `alphaCutoff` of an alpha test `greater_equal` `reference` (Q-1861): (r − 0.5) ÷ 255, r the lowest 8-bit
/// alpha a that passes the engine's test a ÷ 255 >= `reference` (both 32-bit floats, as the GPU compares them), so that
/// under glTF's `alpha >= cutoff` an 8-bit alpha passes in the file exactly when it passes in the engine. `None` when r
/// is 0, every alpha passing (the material is then plain `OPAQUE`); 255.5 ÷ 255 when none does.
pub(super) fn mask_cutoff_greater_equal(reference: f32) -> Option<f64> {
    match (0..=255u8).find(|&alpha| f32::from(alpha) / 255.0 >= reference) {
        Some(0) => None,
        Some(alpha) => Some((f64::from(alpha) - 0.5) / 255.0),
        None => Some(255.5 / 255.0),
    }
}

/// A texture sequence's loop mode as its file names it.
fn loop_mode(mode: LoopMode) -> &'static str {
    match mode {
        LoopMode::Loop => "loop",
        LoopMode::Once => "once",
        LoopMode::PingPong => "ping-pong",
    }
}

/// The glTF alpha mode and cut-off of alpha test `test` (Q-1860, Q-1861): `greater` and `greater_equal` as MASK with
/// their cut-off, another comparison as OPAQUE with the test in `extras`; `None` when there is no test or every alpha
/// passes it (`always`, `greater_equal 0`).
fn alpha_tested(test: AlphaTest, extras: &mut Map<String, Value>) -> Option<(&'static str, Option<f64>)> {
    match test {
        AlphaTest::Compare(Comparison::Greater, reference) => Some(("MASK", Some(mask_cutoff(reference)))),
        AlphaTest::Compare(Comparison::GreaterEqual, reference) => {
            mask_cutoff_greater_equal(reference).map(|cutoff| ("MASK", Some(cutoff)))
        }
        AlphaTest::Compare(Comparison::Always, _) | AlphaTest::Disabled => None,
        AlphaTest::Compare(other, reference) => {
            extras.insert(
                "cs_alpha_test".into(),
                json!(format!("{} {reference}", comparison(other))),
            );
            Some(("OPAQUE", None))
        }
    }
}

fn comparison(comparison: Comparison) -> &'static str {
    comparison.as_str()
}

fn factor(factor: BlendFactor) -> &'static str {
    factor.as_str()
}

impl Exporter<'_> {
    /// The glTF texture of texture asset `id` with `material`'s sampling, embedding its image once, and its texels'
    /// alpha coverage; `Err` with why when the texture does not read (the material is then written without it).
    fn texture(&mut self, id: &str, material: &Material) -> Result<(usize, Coverage), String> {
        let (image, coverage) = match self.images.get(id) {
            Some(image) => image.clone(),
            None => {
                let image = match texture::png(self.resolver, id) {
                    Ok(png) => {
                        let image = self.glb.png(&png.bytes, id);
                        if let Some(Value::Object(object)) = self.glb.images.get_mut(image) {
                            object.insert("extras".into(), png.extras);
                        }
                        Ok((image, png.coverage))
                    }
                    Err(error) => Err(error.to_string()),
                };
                self.images.insert(id.to_owned(), image.clone());
                image
            }
        }?;
        let sampling = material.sampling(&self.profile.material);
        let mag = match sampling.filter {
            Filter::Point => NEAREST,
            Filter::Linear => LINEAR,
        };
        let min = match (sampling.filter, sampling.mip_filter) {
            (Filter::Point, MipFilter::None) => NEAREST,
            (Filter::Linear, MipFilter::None) => LINEAR,
            (Filter::Point, MipFilter::Point) => NEAREST_MIPMAP_NEAREST,
            (Filter::Linear, MipFilter::Point) => LINEAR_MIPMAP_NEAREST,
            (Filter::Point, MipFilter::Linear) => NEAREST_MIPMAP_LINEAR,
            (Filter::Linear, MipFilter::Linear) => LINEAR_MIPMAP_LINEAR,
        };
        let wrap = match sampling.address {
            Address::Wrap => REPEAT,
            Address::Clamp => CLAMP_TO_EDGE,
            Address::Mirror => MIRRORED_REPEAT,
        };
        let key = [mag, min, wrap, wrap];
        let sampler = match self.samplers.get(&key) {
            Some(&sampler) => sampler,
            None => {
                self.glb.samplers.push(json!({
                    "magFilter": mag,
                    "minFilter": min,
                    "wrapS": wrap,
                    "wrapT": wrap,
                }));
                let sampler = self.glb.samplers.len() - 1;
                self.samplers.insert(key, sampler);
                sampler
            }
        };
        let texture = match self.textures.get(&(image, sampler)) {
            Some(&texture) => texture,
            None => {
                self.glb
                    .textures
                    .push(json!({ "source": image, "sampler": sampler }));
                let texture = self.glb.textures.len() - 1;
                self.textures.insert((image, sampler), texture);
                texture
            }
        };
        Ok((texture, coverage))
    }

    /// The texture sequence that texture asset `id` is (TEX-030), read once.
    fn sequence(&mut self, id: &str) -> Option<Sequence> {
        if let Some(sequence) = self.sequences.get(id) {
            return sequence.clone();
        }
        let sequence = texture::sequence_of(self.resolver, id);
        self.sequences.insert(id.to_owned(), sequence.clone());
        sequence
    }

    /// The flipbook of `material`'s first texture stage (Q-1861), with its frame textures (`None` drawing none):
    /// inline frames at the material's `texture_fps`, looping as the engine's material clock does (MESH-022), or a
    /// texture sequence asset at its `frame_rate` with its loop mode (TEX-030); `None` for fewer than two frames.
    pub(super) fn flipbook_of(&mut self, material: &Material) -> Option<(Vec<Option<String>>, Flipbook)> {
        let (frames, rate, end) = match &material.texture {
            TextureSource::Frames { fps, frames } => (frames.clone(), *fps, FlipbookEnd::Loop),
            TextureSource::Single(id) => {
                let sequence = self.sequence(id)?;
                let end = match sequence.loop_mode() {
                    LoopMode::Loop => FlipbookEnd::Loop,
                    LoopMode::Once => FlipbookEnd::Hold,
                    LoopMode::PingPong => FlipbookEnd::PingPong,
                };
                let frames = sequence.frames().iter().cloned().map(Some).collect();
                (frames, sequence.frame_rate() as f32, end)
            }
            TextureSource::None => return None,
        };
        let count = frames.len();
        (count >= 2).then_some((
            frames,
            Flipbook {
                count,
                rate,
                end,
                offset: 0,
            },
        ))
    }

    /// For a plug's or cloak's `material` that flips 2 to 32 frame textures (Q-1861), one material per frame, each
    /// `material` drawing its frame's texture, named `<name>:frame:<k>`, and the flipbook; `None` for one texture or
    /// a longer flipbook, which draws its first frame with the frame list in the material's `extras`.
    pub(super) fn frame_materials(
        &mut self,
        name: &str,
        material: &Material,
        glowing: Option<Glowing>,
    ) -> Result<Option<(Flipbook, Vec<usize>)>, ExportError> {
        let Some((frames, flipbook)) = self.flipbook_of(material) else {
            return Ok(None);
        };
        if frames.len() > MAX_FLIPBOOK_FRAMES {
            return Ok(None);
        }
        let mut materials = Vec::new();
        for (frame, texture) in frames.into_iter().enumerate() {
            let mut single = material.clone();
            single.texture = texture.map_or(TextureSource::None, TextureSource::Single);
            materials.push(self.material(&format!("{name}:frame:{frame}"), &single, glowing)?);
        }
        Ok(Some((flipbook, materials)))
    }

    /// Writes `material` as a glTF material named `name` and returns its index.
    pub fn material(
        &mut self,
        name: &str,
        material: &Material,
        glowing: Option<Glowing>,
    ) -> Result<usize, ExportError> {
        let mut extras = Map::new();
        let (texture, coverage) = match first_texture(material) {
            Some(id) => match self.texture(id, material) {
                Ok((texture, coverage)) => (Some(texture), Some(coverage)),
                Err(reason) => {
                    extras.insert(
                        "cs_texture_error".into(),
                        json!({ "texture": id, "reason": reason }),
                    );
                    (None, None)
                }
            },
            None => (None, None),
        };
        let mut pbr = Map::new();
        pbr.insert("baseColorFactor".into(), numbers(&material.diffuse));
        pbr.insert("metallicFactor".into(), json!(0.0));
        pbr.insert("roughnessFactor".into(), json!(1.0));
        if let Some(texture) = texture {
            pbr.insert("baseColorTexture".into(), json!({ "index": texture }));
        }
        let mut out = Map::new();
        out.insert("name".into(), json!(name));
        out.insert("pbrMetallicRoughness".into(), Value::Object(pbr));

        let effect = glowing == Some(Glowing::Effect);
        let test = material.alpha_test_or(&self.profile.material);
        let (mode, cutoff) = match material.blend {
            _ if effect => ("BLEND", None),
            Blend::Factors {
                dst: BlendFactor::One,
                ..
            } => ("BLEND", None),
            // Q-2203: an `alpha`-blended part, which Blender's importer would draw unsorted as BLEND, by its alpha
            // test when it has one, else by its base texture's alpha; BLEND when it has no texture that reads or
            // its diffuse alpha is below 1.
            Blend::Factors { .. } => alpha_tested(test, &mut extras).unwrap_or(match coverage {
                _ if material.diffuse[3] < 1.0 => ("BLEND", None),
                Some(Coverage::Opaque) => ("OPAQUE", None),
                Some(Coverage::Cutout) => ("MASK", Some(0.5)),
                Some(Coverage::Translucent) | None => ("BLEND", None),
            }),
            Blend::Opaque => alpha_tested(test, &mut extras).unwrap_or(("OPAQUE", None)),
        };
        out.insert("alphaMode".into(), json!(mode));
        if let Some(cutoff) = cutoff {
            out.insert("alphaCutoff".into(), Value::from(cutoff));
        }
        if material.two_sided || effect {
            out.insert("doubleSided".into(), json!(true));
        }
        // Q-1860: every effect material says how the engine blends it, `none` when it draws it unblended (glTF has
        // only BLEND for it); any other material says so only when it blends.
        match material.blend {
            Blend::Factors { src, dst } => {
                let kind = if dst == BlendFactor::One { "add" } else { "alpha" };
                extras.insert("cs_blend".into(), json!(kind));
                extras.insert("cs_blend_factors".into(), json!([factor(src), factor(dst)]));
            }
            Blend::Opaque if effect => {
                extras.insert("cs_blend".into(), json!("none"));
            }
            Blend::Opaque => {}
        }
        if let Some(stage) = &material.texture2 {
            extras.insert(
                "cs_texture2".into(),
                json!({ "texture": stage.texture, "mode": stage.mode.as_str(), "uv": stage.uv.as_str() }),
            );
        }
        if let TextureSource::Frames { fps, frames } = &material.texture {
            extras.insert(
                "cs_texture_frames".into(),
                json!({ "fps": fps, "frames": frames }),
            );
        }
        if let TextureSource::Single(id) = &material.texture
            && let Some(sequence) = self.sequence(id)
        {
            extras.insert(
                "cs_texture_sequence".into(),
                json!({
                    "frames": sequence.frames(),
                    "frame_rate": sequence.frame_rate(),
                    "loop_mode": loop_mode(sequence.loop_mode()),
                }),
            );
        }
        let index = self.glb.materials.len();
        match glowing {
            Some(Glowing::Effect) => {
                out.insert("emissiveFactor".into(), json!([1.0, 1.0, 1.0]));
                if let Some(texture) = texture {
                    out.insert("emissiveTexture".into(), json!({ "index": texture }));
                }
                out.insert(
                    "extensions".into(),
                    json!({ "KHR_materials_emissive_strength": { "emissiveStrength": 1.0 } }),
                );
                self.glb.use_extension("KHR_materials_emissive_strength");
            }
            Some(Glowing::Item(row)) => {
                // ITM-087: the emissive colour is 1 for `steady`, the entity's pulse for `pulse` (0 at its start).
                let steady = row.mode == EmissiveMode::Steady;
                out.insert(
                    "emissiveFactor".into(),
                    if steady {
                        json!([1.0, 1.0, 1.0])
                    } else {
                        json!([0.0, 0.0, 0.0])
                    },
                );
                if let Some(texture) = texture {
                    out.insert("emissiveTexture".into(), json!({ "index": texture }));
                }
                extras.insert(
                    "cs_emissive".into(),
                    json!({ "mode": if steady { "steady" } else { "pulse" }, "brighten": row.brighten }),
                );
                if !steady {
                    let timing = self.profile.items.emissive_timing();
                    extras.insert(
                        "cs_emissive_timing".into(),
                        json!({ "rise": timing.rise, "hold": timing.hold, "fall": timing.fall, "cycle": timing.cycle }),
                    );
                    self.pulses.push(Pulse::Emissive {
                        material: index,
                        timing,
                    });
                }
            }
            None => {}
        }
        if !extras.is_empty() {
            out.insert("extras".into(), Value::Object(extras));
        }
        self.glb.materials.push(Value::Object(out));
        Ok(index)
    }
}
