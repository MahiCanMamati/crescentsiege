//! Shared UI render targets for dressed characters.

use std::{f32::consts::PI, time::Duration};

use cs_engine::{
    assets::{Assets, LOAD_TIMEOUT, ReleaseProfile, Result, ScriptedWeaponVisuals, read_kind},
    scene::{Character, Object, Preview, SceneRenderer, View, camera::Camera, character::AnimationSource},
};
use cs_formats::{
    character::{descriptor, skeleton::Skeleton},
    table::Value,
};
use cs_pack_core::AssetKind;
use cs_platform::window::PixelSize;
use cs_profile::{
    Profile, ProfileSource,
    engine::{items_ui::InventoryPreview, merchant_profile::PreviewLight},
};
use cs_render::{RenderOptions, ui::UiTextureView, wgpu};
use cs_world::{
    items::{
        ItemAudience, ItemCatalog,
        outfit::{BackOverride, Outfit, WornWear},
    },
    looks::{Appearance, FormLook, LookDimensions, LookSource, LooksTable},
    movement::Vec3,
};

use crate::front::FrontRuntime;

/// The draw-list key for the live render target. This is outside the asset ID syntax.
pub const TEXTURE: &str = "@inventory-preview";
pub const CLOAK_TEXTURE: &str = "@cloak-preview";

pub const ITEM_TEXTURE: &str = "@item-preview";

/// How the UI shows an area model's own target: its colour is premultiplied, so it composites ONE/INVSRCALPHA and
/// shows as the model drawn straight over the window, its blended parts included (IWN-023, Q-2033).
pub fn area_model_ui_view(target: Option<wgpu::TextureView>) -> Option<UiTextureView> {
    target.map(UiTextureView::Premultiplied)
}

/// A character model an area control shows: its quad over the area `area` of the window whose root is `root`.
#[derive(Debug, Clone)]
pub(crate) struct AreaModel {
    pub root: cs_ui::NodeId,
    pub area: cs_ui::NodeId,
    pub quad: cs_ui::draw::UiQuad,
}

/// Draws `root`'s control tree (skipping `skip`) with `model`'s quad at its area's place in the layout's drawing
/// order (LAY-002, Q-1646): layout controls after the area draw over the model. Unlike run-time item and skill
/// icons (UIS-065), the model is not lifted over the window's controls. Nothing is shown for a hidden area.
pub(crate) fn draw_with_model(
    controls: &mut cs_ui::controls::Controls,
    tree: &cs_ui::tree::UiTree,
    (root, skip): (cs_ui::NodeId, &[cs_ui::NodeId]),
    model: Option<(cs_ui::NodeId, cs_ui::draw::UiQuad)>,
    list: &mut cs_ui::draw::UiDrawList,
) -> std::result::Result<(), cs_ui::text::TextError> {
    let place =
        controls.draw_control_tree_marked(tree, root, skip, model.as_ref().map(|(area, _)| *area), list)?;
    if let (Some((_, quad)), Some(place)) = (model, place) {
        list.quads.insert(place.min(list.quads.len()), quad);
    }
    Ok(())
}

#[derive(Debug)]
pub struct PreviewRequest {
    pub rect: cs_formats::layout::Rect,
    pub angle: f32,
    pub dressing: Dressing,
    pub portrait: Option<Portrait>,
}

#[derive(Debug, Clone, Copy)]
pub struct Portrait {
    pub height: f32,
    pub light: PreviewLight,
}

#[derive(Debug, PartialEq)]
pub struct Dressing {
    pub source: LookSource,
    pub equipment: Vec<(u8, u32)>,
    pub cloak: Option<BackOverride>,
    /// The worn durability whose overlays the parts show (ITM-077); [WornWear::Unknown] shows none.
    pub wear: WornWear,
}

impl Dressing {
    pub fn outfit(
        &self,
        catalog: &Catalog,
        descriptor: &descriptor::Character,
        skeleton: &Skeleton,
    ) -> Option<Outfit> {
        let mut outfit = catalog.looks.dress_with_back(
            &catalog.items,
            self.source,
            &self.equipment,
            descriptor,
            skeleton,
            self.cloak.as_ref(),
        )?;
        outfit.apply_wear(catalog.items.profile().wear_overlays(), &self.wear);
        Some(outfit)
    }

    fn form_scale(&self) -> f32 {
        match self.source {
            LookSource::Player { form: Some(form), .. } => form.scale,
            _ => 1.0,
        }
    }

    /// Model-space placement multiplier. The renderer applies the descriptor's own scale.
    pub fn portrait_scale(&self, portrait: Portrait, base_height: f32) -> f32 {
        portrait.normalization(base_height) * self.form_scale()
    }
}

impl Portrait {
    fn normalization(self, base_height: f32) -> f32 {
        self.height / base_height
    }
}

#[derive(Debug)]
pub struct Catalog {
    pub(crate) looks: LooksTable,
    pub(crate) items: ItemCatalog,
}

impl Catalog {
    /// Opens the looks and item tables; hands are dressed with `rules`' scripted `weapon_visuals` when it binds one
    /// (FXR-086).
    pub(crate) fn load(
        profile: &Profile,
        items: cs_profile::engine::items::ItemProfile,
        source: &dyn ProfileSource,
        rules: Option<&std::sync::Arc<std::sync::Mutex<cs_script::ScriptHost>>>,
    ) -> Result<Self> {
        Ok(Self {
            looks: LooksTable::open_from(profile.tables(), source)?,
            items: ItemCatalog::open(items, source, ItemAudience::Client)?
                .with_weapon_visuals(ScriptedWeaponVisuals::bind(rules)),
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Renderer {
    catalog: Option<Catalog>,
    scene: Option<SceneRenderer>,
    actor: Option<Actor>,
}

#[derive(Debug)]
struct Actor {
    dressing: Dressing,
    object: Object,
    dimensions: LookDimensions,
}

impl Renderer {
    pub(crate) fn prepare_preview(
        &mut self,
        front: &FrontRuntime,
        assets: &mut Assets,
        options: RenderOptions,
        preview: Option<PreviewRequest>,
        ambient: [f32; 3],
    ) -> Result<Option<wgpu::TextureView>> {
        let Some(PreviewRequest {
            rect: [l, t, r, b],
            dressing,
            angle,
            portrait,
        }) = preview
        else {
            return Ok(None);
        };
        let size = target_size([l, t, r, b]);
        if size.is_empty() {
            return Ok(None);
        }

        if matches!(
            dressing.source,
            LookSource::Player {
                race_class_look: None,
                form: None,
                ..
            }
        ) {
            return Ok(None);
        }
        let settings = InventoryPreview::from_profile(&front.content.profile).ok_or("missing iwn.preview")?;
        // IXC-025 uses the live player's form for fit_form even when the portrait shows another look.
        let non_siege_form = front
            .player_preview_form()
            .is_some_and(|row| row.get("siege") == Some(Value::Bool(false)));
        if self.actor.as_ref().is_none_or(|actor| actor.dressing != dressing) {
            let catalog = front.content.item_preview_catalog();
            if portrait.is_some() && catalog.is_none() {
                return Ok(None);
            }
            if catalog.is_none() && self.catalog.is_none() {
                self.catalog = Some(Catalog::load(
                    &assets.profile.profile,
                    (*assets.profile.items).clone(),
                    &ReleaseProfile(&assets.resolver),
                    assets.profile.rules.as_ref(),
                )?);
            }
            let Some(catalog) = catalog.or(self.catalog.as_ref()) else {
                return Ok(None);
            };
            let Some(row) = catalog.looks.select(dressing.source) else {
                self.actor = None;
                return Ok(None);
            };
            let id = row.character.parse()?;
            self.actor = assets.with_texture_quality(assets.texture_groups.characters, |assets| {
                let descriptor = Character::read_descriptor(assets, &id)?;
                let animation = AnimationSource::load(&assets.resolver, &assets.profile, &descriptor)?;
                let skeleton = animation.skeleton();
                let Some(outfit) = dressing.outfit(catalog, &descriptor, skeleton) else {
                    return Ok(None);
                };
                let mut dimensions = outfit.dimensions;
                let scale = if let Some(portrait) = portrait {
                    let LookSource::Player {
                        race_class_look: Some(base),
                        ..
                    } = dressing.source
                    else {
                        return Ok(None);
                    };
                    let Some(base) = catalog.looks.get(base) else {
                        return Ok(None);
                    };
                    let base_model = if base.character != row.character {
                        let descriptor = Character::read_descriptor(assets, &base.character.parse()?)?;
                        let skeleton = Skeleton::from_slice(&read_kind(
                            &assets.resolver,
                            &descriptor.skeleton.parse()?,
                            AssetKind::Skeleton,
                        )?)?;
                        Some((descriptor, skeleton))
                    } else {
                        None
                    };
                    let (descriptor, skeleton) = base_model
                        .as_ref()
                        .map_or((&descriptor, skeleton), |(descriptor, skeleton)| {
                            (descriptor, skeleton)
                        });
                    let height = skeleton.height(descriptor.scale[1]);
                    if !height.is_finite() || height <= 0.0 {
                        return Err(
                            format!("{}: invalid preview model height {height}", base.character).into(),
                        );
                    }
                    let normalization = portrait.normalization(height);
                    dimensions.height *= normalization;
                    dimensions.radius *= normalization;
                    dressing.portrait_scale(portrait, height)
                } else {
                    dressing.form_scale()
                };
                let mut character = Character::load_outfit(assets, &id, descriptor, animation, outfit)?;
                assets.textures.finish_pending(LOAD_TIMEOUT)?;
                character.check()?;
                if let Some(idle) = character.clips().index_of("idle")
                    && character.main() != idle
                {
                    character.locomotion(idle, false)?;
                }
                let mut object: Object = Preview::Character(Box::new(character)).into();
                object.placement.scale = Vec3::splat(scale);
                Ok(Some(Actor {
                    dressing,
                    dimensions,
                    object,
                }))
            })?;
        }
        let Some(actor) = &mut self.actor else {
            return Ok(None);
        };
        actor.object.placement.heading = angle;
        let camera = preview_camera(actor.dimensions, settings, non_siege_form);
        let elapsed = Duration::from_secs_f32(front.front_time().dt);
        // IXC-025 lights its model with its own light; every area model samples by `iwn.preview.filter` (Q-2030).
        let view = View::area_model(
            &camera,
            size,
            elapsed,
            ambient,
            portrait.map_or(settings.light, |portrait| portrait.light),
            settings.filter,
        );
        if self.scene.is_none() {
            self.scene = Some(SceneRenderer::new(&assets.gpu, options)?);
        }
        let Some(scene) = &mut self.scene else {
            return Ok(None);
        };
        Ok(Some(
            scene
                .prepare_lit(size, assets, std::slice::from_mut(&mut actor.object), &view)?
                .into_texture(),
        ))
    }
}

impl FrontRuntime {
    pub(crate) fn player_preview_look(&self) -> Option<LookSource> {
        let character = &self.world_player()?.character.summary;
        let appearance = self
            .world_entities()
            .and_then(|store| store.own_entity())
            .map_or(character.appearance.as_slice(), |entity| {
                entity.outfit.appearance.as_slice()
            });
        let race_class_look = self
            .content
            .profile
            .front_data()
            .creation
            .looks(u32::from(character.race), u32::from(character.class));
        Some(LookSource::Player {
            race_class_look,
            appearance: Appearance {
                face: appearance.first().copied().map(u32::from),
                hair: appearance.get(1).copied().map(u32::from),
            },
            form: None,
        })
    }

    /// Model inputs for the inventory window, with its own configured turn.
    pub fn inventory_character_preview(&self) -> Option<PreviewRequest> {
        self.own_worn_preview(self.inventory_preview()?)
    }

    /// As [Self::equipped_preview], with the own player's wear overlays (ITM-077, Q-1571): the same
    /// worn durability the world dresses the own character with.
    pub(crate) fn own_worn_preview(
        &self,
        place: (cs_formats::layout::Rect, Vec<(u8, u32)>),
    ) -> Option<PreviewRequest> {
        let mut preview = self.equipped_preview(place)?;
        preview.dressing.wear = self
            .world_entities()
            .and_then(|store| store.own_entity())
            .map_or(WornWear::Unknown, |own| own.worn_wear(true));
        Some(preview)
    }

    pub(crate) fn equipped_preview(
        &self,
        (rect, equipment): (cs_formats::layout::Rect, Vec<(u8, u32)>),
    ) -> Option<PreviewRequest> {
        let settings = InventoryPreview::from_profile(&self.content.profile)?;
        let mut source = self.player_preview_look()?;
        if let LookSource::Player { form, .. } = &mut source {
            *form = self.player_preview_form().map(FormLook::from_row);
        }
        Some(PreviewRequest {
            rect,
            angle: settings.turn.to_radians(),
            dressing: Dressing {
                source,
                equipment,
                cloak: None,
                wear: WornWear::Unknown,
            },
            portrait: None,
        })
    }

    fn player_preview_form(&self) -> Option<cs_formats::table::RowRef<'_>> {
        let id = self.world_entities()?.own_entity()?.outfit.form?;
        self.content.tables.get("forms")?.get(id)
    }
}

/// IWN-023: the model renders into a target of exactly its area's size, composited over that area only, so
/// nothing of it reaches past the control's rectangle whatever the model's width.
fn target_size([l, t, r, b]: cs_formats::layout::Rect) -> PixelSize {
    PixelSize {
        width: r.saturating_sub(l).max(0) as u32,
        height: b.saturating_sub(t).max(0) as u32,
    }
}

pub(crate) fn turn_preview(angle: f32, delta: f32) -> f32 {
    (angle + delta + 180.0).rem_euclid(360.0) - 180.0
}

fn preview_camera(dimensions: LookDimensions, settings: InventoryPreview, non_siege_form: bool) -> Camera {
    let height = if non_siege_form {
        (dimensions.height * settings.fit_form).max(2.0 * dimensions.radius)
    } else {
        dimensions.height * settings.fit
    };
    let target = Vec3::Y * (height * 0.5);
    // The eye distance only sets depth. Leave room for the actor on both sides of the pivot.
    let distance = target.y + dimensions.radius + 1.0;
    Camera {
        target,
        distance,
        far: 2.0 * distance,
        yaw: PI,
        pitch: -settings.pitch.to_radians(),
        orthographic_height: Some(height),
        ..Camera::default()
    }
}

#[cfg(test)]
mod tests {
    use cs_render::shading::LightKind;

    use super::*;

    fn preview_settings() -> InventoryPreview {
        use cs_profile::engine::{engine_tables, profile_schema};
        let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
        InventoryPreview::from_profile(&profile).unwrap()
    }

    #[test]
    fn t_iwn_023_preview_uses_the_fitted_height_and_control_aspect() {
        let settings = preview_settings();
        let dimensions = LookDimensions {
            height: 1.8,
            radius: 0.9,
            scale: [1.0; 3],
        };
        let size = PixelSize {
            width: 155,
            height: 270,
        };
        let camera = preview_camera(dimensions, settings, false);
        let view = View::preview(&camera, size, Duration::ZERO, Default::default());
        let project = |point: Vec3| view.clip().project_point3(point);
        let fitted = dimensions.height * settings.fit;
        let centre = Vec3::Y * (fitted * 0.5);
        let projected_centre = project(centre);
        assert!(projected_centre.x.abs() < 1e-6 && projected_centre.y.abs() < 1e-6);
        assert_eq!(camera.pitch, -settings.pitch.to_radians());
        assert!(camera.eye().z > 0.0);
        let left = cs_world::movement::facing(turn_preview(0.0, -20.0).to_radians());
        let right = cs_world::movement::facing(turn_preview(0.0, 20.0).to_radians());
        assert!(left.dot(camera.right()) < 0.0);
        assert!(right.dot(camera.right()) > 0.0);

        let projected_height = |up| {
            (project(centre + up * (dimensions.height * 0.5)).y
                - project(centre - up * (dimensions.height * 0.5)).y)
                * size.height as f32
                * 0.5
        };
        let pixels = size.height as f32 / settings.fit;
        assert!((projected_height(camera.up()) - pixels).abs() <= 1.0);
        assert!((projected_height(Vec3::Y) - pixels * camera.pitch.cos()).abs() < 1e-4);
        let half_width = fitted * size.width as f32 / size.height as f32 * 0.5;
        assert!((project(centre + camera.right() * half_width).x - 1.0).abs() < 1e-6);
    }

    #[test]
    fn t_iwn_023_a_wide_model_is_cut_at_its_area() {
        let settings = preview_settings();
        // A broad synthetic character: shoulders and shield reach 1.6 m either side, wider than its area.
        let dimensions = LookDimensions {
            height: 2.0,
            radius: 1.6,
            scale: [1.0; 3],
        };
        let rect = [195, 215, 402, 572];
        let size = target_size(rect);
        assert_eq!((size.width, size.height), (207, 357));
        let camera = preview_camera(dimensions, settings, false);
        // Only the height fits the view; the width does not widen it (F × the area's width ÷ height).
        assert_eq!(camera.orthographic_height, Some(dimensions.height * settings.fit));
        let view = View::preview(&camera, size, Duration::ZERO, Default::default());
        let project = |point: Vec3| view.clip().project_point3(point);
        let fitted = dimensions.height * settings.fit;
        let centre = Vec3::Y * (fitted * 0.5);
        let half_width = fitted * size.width as f32 / size.height as f32 * 0.5;
        // The view volume's sides are the area's sides...
        for side in [-1.0, 1.0] {
            let x = project(centre + camera.right() * (side * half_width)).x;
            assert!((x - side).abs() < 1e-5, "{x}");
        }
        // ...so the parts past them fall outside it and are clipped, not drawn over the neighbouring slots.
        for side in [-1.0, 1.0] {
            let x = project(centre + camera.right() * (side * dimensions.radius)).x;
            assert!(x.abs() > 1.0, "{x}");
        }
    }

    #[test]
    fn non_siege_form_fit_uses_the_larger_of_padded_height_and_diameter() {
        let settings = preview_settings();
        for (radius, expected) in [(1.0, 3.0), (2.0, 4.0)] {
            let dimensions = LookDimensions {
                height: 2.0,
                radius,
                scale: [1.0; 3],
            };
            let camera = preview_camera(dimensions, settings, true);
            assert_eq!(camera.orthographic_height, Some(expected));
            assert_eq!(camera.target.y, expected * 0.5);
        }
    }

    #[test]
    fn inventory_preview_light_uses_the_camera_s_horizontal_frame_from_the_model_origin() {
        let settings = preview_settings();
        let camera = preview_camera(
            LookDimensions {
                height: 1.8,
                radius: 0.9,
                scale: [1.0; 3],
            },
            settings,
            false,
        );
        let lamp = PreviewLight {
            position: [3.0, 2.0, 10.0],
            ..settings.light
        };
        let size = PixelSize::new(155, 270);
        let view = View::area_model(&camera, size, Duration::ZERO, [0.0; 3], lamp, settings.filter);
        let [light] = view.lights.as_slice() else {
            panic!("expected one light");
        };
        let LightKind::Point {
            position,
            attenuation,
            range,
        } = light.kind
        else {
            panic!("expected point light");
        };
        // Q-2017: the view is pitched, the light is not.
        assert!(settings.pitch.abs() > 1.0);
        assert!((camera.right() - Vec3::X).length() < 1e-5);
        let expected = Vec3::new(3.0, 2.0, 10.0);
        assert!((position - expected).length() < 1e-5, "{position:?}");
        assert_eq!(attenuation, [0.5, 0.0, 0.0]);
        assert_eq!(range, 100.0);
        // Q-2030: the colour is the light's diffuse only, with no specular or ambient term of its own.
        assert_eq!(light.diffuse, [220.0 / 255.0, 1.0, 220.0 / 255.0]);
        assert_eq!(light.specular, [0.0; 3]);
        assert_eq!(light.ambient, [0.0; 3]);
    }

    #[test]
    fn itm_077_the_inventory_preview_shows_the_own_wear_the_world_uses() {
        use cs_proto as wire;
        let mut fixture = crate::front::social_test::Fixture::new("", &[], |_| {});
        let wear = |front: &FrontRuntime| {
            let world = front
                .world_entities()
                .unwrap()
                .own_entity()
                .unwrap()
                .worn_wear(true);
            let preview = front.own_worn_preview(([0, 0, 155, 270], Vec::new())).unwrap();
            assert_eq!(preview.dressing.wear, world);
            // Other previews of the own character show no overlays.
            let plain = front.equipped_preview(([0, 0, 155, 270], Vec::new())).unwrap();
            assert_eq!(plain.dressing.wear, WornWear::Unknown);
            world
        };
        // Before the inventory copy, the own player's `EntityLooks.wear` (Q-1571).
        assert_eq!(wear(&fixture.front), WornWear::Percent(Vec::new()));
        fixture.reply(wire::ServerMessage::EntityLooks(wire::EntityLooks {
            id: 1,
            appearance: vec![],
            equipment: vec![],
            form: 0,
            wear: Some(vec![wire::WearEntry { slot: 7, percent: 20 }]),
        }));
        assert_eq!(wear(&fixture.front), WornWear::Percent(vec![(7, 20)]));
        // Then the choices from the inventory copy, here with nothing worn.
        fixture.reply(wire::ServerMessage::Inventory(wire::Inventory {
            money: 0,
            weight: 0,
            capacity: 0,
            areas: vec![],
            slots: vec![],
        }));
        assert_eq!(wear(&fixture.front), WornWear::Chosen(Vec::new()));
    }

    /// IWN-023, Q-2033: headless area model draws composited over a window as the UI shows them.
    #[cfg(all(feature = "gpu", feature = "dev"))]
    mod gpu {
        use cs_engine::assets::RuntimeProfile;
        use cs_formats::gltf::{
            AccessorData, AccessorSpec, CS_MATERIAL, ElementType, GlbBuilder, Mesh, Node, Primitive, Scene,
        };
        use cs_formats::mesh::{Blend, BlendFactor, Material};
        use cs_platform::config::{Player, Registry};
        use cs_profile::engine::items_ui::PreviewFilter;
        use cs_render::settings::{RenderSettings, config_keys};
        use cs_render::{ColourPipeline, GpuDevice, OffscreenTarget, ui::UiRenderer};
        use cs_ui::draw::{UiDrawList, UiFilter, UiQuad, UiTexture};

        use super::*;
        use crate::capture::Content;

        /// Three 1 m columns, 10 pixels each.
        const SIZE: PixelSize = PixelSize::new(30, 10);
        /// The window under the area: packed ARGB, and its channels.
        const WINDOW: u32 = 0xFF20_40C0;
        const WINDOW_RGB: [f32; 3] = [32.0, 64.0, 192.0];

        /// A two-sided 1 m quad on the origin facing +z, drawn with `material`.
        fn quad(material: &Material) -> Vec<u8> {
            let mut builder = GlbBuilder::new();
            let corners = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
            let positions = corners.iter().flat_map(|&[x, y]| [x, y, 0.0]).collect();
            let position = builder
                .add_accessor(
                    AccessorSpec::new(AccessorData::F32(positions), ElementType::Vec3)
                        .vertex()
                        .bounds(),
                )
                .unwrap();
            let normal = builder
                .add_accessor(
                    AccessorSpec::new(AccessorData::F32([0.0, 0.0, 1.0].repeat(4)), ElementType::Vec3)
                        .vertex(),
                )
                .unwrap();
            let indices = builder
                .add_accessor(
                    AccessorSpec::new(AccessorData::U16(vec![0, 1, 2, 0, 2, 3]), ElementType::Scalar).index(),
                )
                .unwrap();
            let mut primitive = Primitive::default();
            primitive.attributes.insert("POSITION".into(), position);
            primitive.attributes.insert("NORMAL".into(), normal);
            primitive.indices = Some(indices);
            let mut gltf_material = cs_formats::gltf::Material::default();
            gltf_material
                .extensions
                .insert(CS_MATERIAL.into(), material.to_json());
            builder.document_mut().materials.push(gltf_material);
            builder.require_extension(CS_MATERIAL);
            primitive.material = Some(0);
            let document = builder.document_mut();
            let mut mesh = Mesh::default();
            mesh.primitives.push(primitive);
            document.meshes.push(mesh);
            let mut node = Node::default();
            node.mesh = Some(0);
            document.nodes.push(node);
            let mut scene = Scene::default();
            scene.nodes.push(0);
            document.scenes.push(scene);
            builder.finish().unwrap()
        }

        /// A material whose colour is `rgb` whatever the light, with diffuse alpha `alpha`, blended by `blend`.
        fn flat(rgb: [f32; 3], alpha: f32, blend: Blend) -> Material {
            let [r, g, b] = rgb;
            let mut material = Material::default();
            material.diffuse = [0.0, 0.0, 0.0, alpha];
            material.ambient = [0.0, 0.0, 0.0, 1.0];
            material.emissive = [r, g, b, 1.0];
            material.blend = blend;
            material.two_sided = true;
            material
        }

        /// The direct draw of colour `rgb` (0–1) at alpha `alpha` over `under` (0–255): SRCALPHA/INVSRCALPHA.
        fn over(rgb: [f32; 3], alpha: f32, under: [f32; 3]) -> [f32; 3] {
            std::array::from_fn(|channel| alpha * rgb[channel] * 255.0 + (1.0 - alpha) * under[channel])
        }

        /// IWN-023, Q-2033: an area model drawn into its own target and composited over the window shows as the model
        /// drawn straight over the window: an opaque-blend part of alpha a as a·c + (1 − a)·window, and a blended part
        /// of alpha a over the empty area or over an opaque part of the model as SRCALPHA/INVSRCALPHA over what is
        /// behind it.
        #[test]
        fn iwn_023_the_area_model_composites_as_its_direct_draw_over_the_window() {
            let blended = Blend::Factors {
                src: BlendFactor::SrcAlpha,
                dst: BlendFactor::InvSrcAlpha,
            };
            let red = [0.8, 0.2, 0.2];
            let green = [0.1, 0.9, 0.1];
            let yellow = [0.9, 0.8, 0.1];
            let meshes = [
                ("meshes/area_opaque_half.glb", flat(red, 0.5, Blend::Opaque)),
                ("meshes/area_blended_half.glb", flat(yellow, 0.5, blended)),
                ("meshes/area_backing.glb", flat(green, 1.0, Blend::Opaque)),
            ];
            let folder = tempfile::tempdir().unwrap();
            cs_testdata::generate(folder.path()).unwrap();
            for (id, material) in &meshes {
                std::fs::write(folder.path().join(id), quad(material)).unwrap();
            }
            let resolver = Content::open(folder.path()).unwrap().resolver().unwrap();
            let profile = RuntimeProfile::load(&resolver, &[]).unwrap();
            let config = Registry::<Player>::new(config_keys())
                .unwrap()
                .load_with_env(Default::default(), &Default::default(), &[])
                .unwrap();
            let render = RenderSettings::from_config(&config).unwrap();
            let options = render.render_options(profile.render);
            assert_eq!(
                options.color_pipeline,
                ColourPipeline::Gamma,
                "the formulas blend stored values"
            );
            let mut assets = Assets::new(GpuDevice::headless().unwrap(), resolver, profile, &render).unwrap();

            // Left: the opaque-blend half; middle: the blended half alone; right: the blended half in front of the
            // opaque backing.
            let mut objects = [
                ("meshes/area_opaque_half.glb", [-1.0, 0.0, 0.0]),
                ("meshes/area_blended_half.glb", [0.0, 0.0, 0.0]),
                ("meshes/area_backing.glb", [1.0, 0.0, 0.0]),
                ("meshes/area_blended_half.glb", [1.0, 0.0, 0.25]),
            ]
            .map(|(id, [x, y, z])| {
                let preview = Preview::load(&mut assets, &id.parse().unwrap(), AssetKind::Mesh).unwrap();
                let mut object = Object::from(preview);
                object.placement.position = Vec3::new(x, y, z);
                object
            });
            let camera = Camera {
                target: Vec3::ZERO,
                distance: 3.0,
                far: 6.0,
                yaw: PI,
                pitch: 0.0,
                orthographic_height: Some(1.0),
                ..Camera::default()
            };
            let lamp = PreviewLight {
                position: [0.0, 2.0, 10.0],
                colour: 0xFFDC_FFDC,
                attenuation: 0.5,
                range: 100.0,
            };
            let view = View::area_model(
                &camera,
                SIZE,
                Duration::ZERO,
                [0.0; 3],
                lamp,
                PreviewFilter::Point,
            );
            let mut scene = SceneRenderer::new(&assets.gpu, options).unwrap();
            let target = scene
                .prepare_lit(SIZE, &assets, &mut objects, &view)
                .unwrap()
                .into_texture();

            let rect = [0.0, 0.0, SIZE.width as f32, SIZE.height as f32];
            let quad = |texture, colour| UiQuad {
                texture,
                rect,
                uv: rect,
                colour,
                filter: UiFilter::Point,
            };
            let list = UiDrawList {
                quads: vec![
                    quad(UiTexture::Solid, WINDOW),
                    quad(UiTexture::Asset(TEXTURE.into()), 0xFFFF_FFFF),
                ],
                ..UiDrawList::default()
            };
            let mut ui = UiRenderer::new(&assets.gpu, options).unwrap();
            let prepared = ui
                .prepare_with_textures(SIZE, &list, |id| {
                    assert_eq!(id, TEXTURE);
                    area_model_ui_view(Some(target.clone())).unwrap()
                })
                .unwrap();
            let mut output = OffscreenTarget::with_device(&assets.gpu, SIZE, options).unwrap();
            output
                .render_with_ui(wgpu::Color::BLACK, |_| {}, &prepared)
                .unwrap();
            let image = output.read_back().unwrap();

            for (column, expected) in [
                (0, over(red, 0.5, WINDOW_RGB)),
                (1, over(yellow, 0.5, WINDOW_RGB)),
                (2, over(yellow, 0.5, over(green, 1.0, WINDOW_RGB))),
            ] {
                let (x, y) = (column * 10 + 5, 5);
                let at = ((y * SIZE.width + x) * 4) as usize;
                let pixel = &image.rgba[at..at + 4];
                for channel in 0..3 {
                    assert!(
                        (f32::from(pixel[channel]) - expected[channel]).abs() <= 2.0,
                        "column {column}: {pixel:?}, expected {expected:?}"
                    );
                }
            }
        }
    }
}
