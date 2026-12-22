#[cfg(feature = "gpu")]
use std::{convert::Infallible, time::Duration};

#[cfg(feature = "gpu")]
use cs_formats::gltf::Gltf;
use cs_formats::{
    effect::{BillboardMode, BillboardPart, EffectPart, PartCommon},
    gltf::{AccessorData, AccessorSpec, CS_MATERIAL, CS_SHAPE, ElementType, GlbBuilder, Mesh, Node},
    mesh::BlendFactor,
    shape::{self, ShapeRoot},
    zone::{CellType, Grid, GridLists, Header, Object, ObjectEffect as PlacementEffect, ObjectFlags, Zone},
};
#[cfg(feature = "gpu")]
use cs_platform::window::PixelSize;
use cs_profile::{MemorySource, Profile, engine};
use cs_render::material::Material;
#[cfg(feature = "gpu")]
use cs_render::{
    MeshCache, MeshCacheConfig, MeshVertexLayout, OffscreenTarget, RenderOptions, RgbaImage, TextureCache,
    TextureCacheConfig,
    material::MaterialDefaults,
    passes::{ClassicRenderer, PassSettings, ScenePass},
    shading::{Camera, LightingSettings, Scene},
    world::objects::{CellRange, ShapeRenderSettings},
};
use cs_world::{
    effects::{EffectCamera, FlatGround},
    zone::{ObjectMotion, PlacedObjects},
};
use glam::{Mat3, Quat, Vec3};

use super::*;
#[cfg(feature = "gpu")]
use crate::assets::LOAD_TIMEOUT;

#[cfg(feature = "gpu")]
const SIZE: PixelSize = PixelSize::new(96, 96);
const SHAPE: &str = "meshes/triangle.glb";
const FX: &str = "effects/board.cseffect";

fn shape_bytes() -> Vec<u8> {
    shape_bytes_with_root_keys(None)
}

fn shape_bytes_with_root_keys(root_keys: Option<[f32; 6]>) -> Vec<u8> {
    let mut builder = GlbBuilder::new();
    let position = builder
        .add_accessor(
            AccessorSpec::new(
                AccessorData::F32(vec![-0.6, -0.6, 0.0, 0.6, -0.6, 0.0, 0.0, 0.8, 0.0]),
                ElementType::Vec3,
            )
            .vertex()
            .bounds(),
        )
        .unwrap();
    let mut primitive = cs_formats::gltf::Primitive::default();
    primitive.attributes.insert("POSITION".into(), position);
    primitive.material = Some(0);
    let mut material = cs_formats::gltf::Material::default();
    let mut authored = Material::default();
    authored.two_sided = true;
    authored.lit = true;
    material.extensions.insert(CS_MATERIAL.into(), authored.to_json());
    let mut mesh = Mesh::default();
    mesh.primitives.push(primitive);
    let mut root = Node::default();
    root.children.push(1);
    root.extensions.insert(
        CS_SHAPE.into(),
        ShapeRoot {
            collision: None,
            climb: None,
        }
        .to_json(),
    );
    if let Some(keys) = root_keys {
        use cs_formats::gltf::{Animation, AnimationSampler, Channel, TargetPath};
        let mut sampler = AnimationSampler::default();
        sampler.input = builder
            .add_accessor(AccessorSpec::new(AccessorData::F32(vec![0.0, 2.0]), ElementType::Scalar).bounds())
            .unwrap();
        sampler.output = builder
            .add_accessor(AccessorSpec::new(
                AccessorData::F32(keys.to_vec()),
                ElementType::Vec3,
            ))
            .unwrap();
        let mut channel = Channel::default();
        channel.target.node = Some(0);
        channel.target.path = TargetPath::Translation;
        let mut animation = Animation::default();
        animation.channels.push(channel);
        animation.samplers.push(sampler);
        builder.document_mut().animations.push(animation);
    }
    let document = builder.document_mut();
    let mut part = Node::default();
    part.mesh = Some(0);
    document.nodes.extend([root, part]);
    document.meshes.push(mesh);
    document.materials.push(material);
    let mut scene = cs_formats::gltf::Scene::default();
    scene.nodes.push(0);
    document.scenes.push(scene);
    document.scene = Some(0);
    builder.require_extension(CS_MATERIAL);
    shape::finish_glb(builder).unwrap()
}

fn zone() -> Zone {
    let make = |position| Object {
        shape: 0,
        home_cell: [0, 0],
        position,
        rotation: Quat::IDENTITY.to_array(),
        scale: [1.0; 3],
        flags: ObjectFlags::default(),
        event_id: 0,
        event_kind: 0,
        nation: 0,
        link_id: 0,
        link_state: 0,
    };
    let mut hidden = make([0.0, 0.0, -4.0]);
    hidden.event_id = 7;
    hidden.flags.server_owned = true;
    let cell_types = vec![CellType::Normal];
    let lists = GridLists::from_lists(&cell_types, 1, [[]]).unwrap();
    Zone {
        header: Header {
            grid_origin: [-32.0; 2],
            sub_cell_size: 64.0,
            sub_cells_per_cell: 1,
            cells_x: 1,
            cells_z: 1,
            map_min: [-32.0; 2],
            map_max: [32.0; 2],
            ray_top: 64.0,
            terrain: "terrain/test.csterrain".into(),
        },
        objects: vec![
            make([0.0, 0.0, -3.0]),
            make([-0.3, 0.0, -2.9]),
            hidden,
            make([0.0, 0.0, 20.0]),
        ],
        shapes: vec![SHAPE.into()],
        object_effects: [0, 2, 3]
            .map(|object| PlacementEffect {
                object,
                effect: FX.into(),
                offset: match object {
                    2 => [1.0, 0.0, 0.0],
                    3 => [0.0, 0.0, -23.0],
                    _ => [0.4, 0.0, 0.0],
                },
                scale: 2.0,
                rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2).to_array(),
            })
            .into(),
        grid: Grid { cell_types, lists },
        faces: Vec::new(),
        arrival: None,
        areas: Vec::new(),
        sound_sets: Vec::new(),
        sound_areas: Vec::new(),
        lights: Vec::new(),
        flags: Vec::new(),
        birds: Vec::new(),
    }
}

fn board() -> EffectPart {
    EffectPart {
        common: PartCommon {
            state: 0b0001_1011,
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::InvSrcAlpha,
            start_time: 0.0,
            life: 0.0,
            fade_in: 0.0,
            fade_out: 0.25,
            hide_time: 0.0,
            show_time: 0.0,
            offset: [0.0; 3],
            velocity: [0.0; 3],
            acceleration: [0.0; 3],
            spin: [0.0; 3],
            frame_rate: 0.0,
            frame_flags: 1,
            frames: vec![None],
        },
        kind: PartKind::Billboard(BillboardPart {
            board_count: 1,
            mode: BillboardMode::Facing,
            flags: 0,
            width: 1.0,
            height: 1.0,
            camera_pull: 0.0,
            grow: [0.0; 2],
            grow_acceleration: [0.0; 2],
            orientation: Mat3::IDENTITY.to_cols_array(),
            turn_rate: 0.0,
            turn_axis: Vec3::Y.to_array(),
        }),
    }
}

fn effects() -> WorldEffects {
    effects_with_flags(1)
}

fn effects_with_flags(flags: u8) -> WorldEffects {
    let bundle = Arc::new(Effect {
        life: 0.0,
        speed: 0.0,
        shake_delay: 0.0,
        forward: 1,
        flags,
        parts: vec![board()],
    });
    WorldEffects {
        runtime: EffectRuntime::new(42).with_factories(PartFactories {
            billboard: BillboardTuning::default().factory(),
            ..PartFactories::default()
        }),
        gameplay: EffectRuntime::new(42),
        gameplay_motion: MotionSettings::default(),
        pending_gameplay_effects: Vec::new(),
        gameplay_projectiles: ProjectileSettings::default(),
        bundles: BTreeMap::from([(FX.into(), bundle)]),
        objects: BTreeMap::new(),
        object_clock: ObjectEffectClock::Always,
        drawable: Vec::new(),
        look_plugs: BTreeMap::new(),
        outfit_plugs: BTreeMap::new(),
        plug_effect_bundles: BTreeMap::new(),
        glows: BTreeMap::new(),
        glow_meshes: BTreeMap::new(),
        mesh_parts: Default::default(),
        emitters: Default::default(),
        images: Images::default(),
        shapes: BTreeMap::new(),
        settings: EffectSettings::default(),
        mesh_settings: MeshProfileSettings::default(),
        owner: Arc::new(()),
        character_batch: EffectBatch::default(),
        status_effects: BTreeMap::new(),
        status_assets: BTreeMap::new(),
        status_frame: 0,
        library: LibraryCache::default(),
        host_pool: None,
        loader: None,
        shape_meshes: BTreeMap::new(),
        bundle_meshes: BTreeMap::new(),
        failed_assets: BTreeSet::new(),
        glow_assets: BTreeMap::new(),
        waiting_gameplay: Vec::new(),
        waiting_points: Vec::new(),
        waiting_status: BTreeMap::new(),
        preloaded: None,
        from_preload: BTreeSet::new(),
        library_load: None,
        unresolved_rows: Vec::new(),
    }
}

/// The release as the effect library and the pooled loads read it, recording each asset ID read and the name of
/// the thread that read it.
pub(super) struct CountingSource {
    pub(super) source: SharedRelease,
    pub(super) reads: Arc<Mutex<Vec<(String, String)>>>,
}

impl cs_profile::ProfileSource for CountingSource {
    fn is_excluded(&self, id: &str) -> bool {
        self.source.is_excluded(id)
    }

    fn asset_kind(&self, id: &str) -> Option<AssetKind> {
        self.source.asset_kind(id)
    }

    fn list(&self, prefix: &str) -> std::result::Result<Vec<String>, cs_profile::SourceError> {
        self.source.list(prefix)
    }

    fn read(&self, id: &str, max_bytes: usize) -> std::result::Result<Vec<u8>, cs_profile::SourceError> {
        let thread = std::thread::current().name().unwrap_or_default().to_owned();
        lock(&self.reads).push((id.to_owned(), thread));
        self.source.read(id, max_bytes)
    }
}

fn simulation_camera() -> EffectCamera {
    EffectCamera {
        eye: Vec3::ZERO,
        look_at: Vec3::NEG_Z,
        direction: Vec3::NEG_Z,
        rotation: Mat3::IDENTITY,
        near: 0.1,
        vertical_fov: 1.0,
        far: f32::INFINITY,
        aspect: None,
    }
}

fn frame(camera: &EffectCamera) -> EffectFrame<'_> {
    EffectFrame {
        camera,
        ground: &FlatGround {
            height: 0.0,
            lift: 0.1,
        },
        detail: EffectSettings::default().detail,
    }
}

#[cfg(feature = "gpu")]
fn untextured_passes() -> PassSettings {
    untextured_passes_shared(false)
}

/// With `shared`, blended effects sort in the transparent pass, which draws after the effects stage (FXR-072).
#[cfg(feature = "gpu")]
fn untextured_passes_shared(shared: bool) -> PassSettings {
    let parts = if shared {
        "['effects', 'render']"
    } else {
        "['effects']"
    };
    let mut source = MemorySource::new()
        .with(
            "profile/profile.toml",
            format!(
                "name = 'object-fx-test'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = {parts}"
            ),
        )
        .with(
            "profile/effects.toml",
            format!("empty_frame = 'untextured'\nshared_transparent_pass = {shared}"),
        );
    if shared {
        source.insert(
            "profile/render.toml",
            "pass_order = ['opaque', 'water', 'effects', 'transparent', 'weather']",
        );
    }
    let profile = Profile::load(
        &source,
        &engine::profile_schema().unwrap(),
        &engine::engine_tables().unwrap(),
    )
    .unwrap();
    PassSettings::from_profile(&profile).unwrap()
}

#[test]
fn t_csc_015_rank_glow_draws_the_effect_mesh_at_the_moving_plug() {
    let mut effects = effects();
    let id = NonZeroU32::new(21).unwrap();
    let descriptor = cs_formats::effect::glow::parse(
        "effects/rank.csglow",
        format!("effect = '{FX}'\njitter_steps = 1").as_bytes(),
    )
    .unwrap();
    effects.glows.insert(id, Arc::new(descriptor));
    let mesh = GlowMesh {
        asset: SHAPE.into(),
        bounds: cs_formats::mesh::Bounds {
            min: [0.0; 3],
            max: [1.0; 3],
        },
        node: glam::Mat4::IDENTITY,
        first_normal: Vec3::Y,
    };
    let (instance, trail) = effects
        .attach_glow(
            WeaponVisuals {
                glow_effect: Some(id),
                ..WeaponVisuals::default()
            },
            Some(&mesh),
        )
        .unwrap();
    let mut instance = instance.unwrap();
    assert!(trail.is_none());
    assert!(instance.tails().is_empty());
    let camera = simulation_camera();
    for x in [0.0, 2.0] {
        let translation = Vec3::new(x, 0.0, -4.0);
        instance.update(0.1, frame(&camera), glam::Mat4::from_translation(translation));
        let mut draw = Vec::new();
        instance.draw(frame(&camera), true, effects.settings, &mut draw);
        let [
            Primitive::GlowLayer {
                mesh,
                world_from_mesh,
                ..
            },
        ] = draw.as_slice()
        else {
            panic!("expected one glow layer on the grade plug");
        };
        assert_eq!(mesh.as_ref(), SHAPE);
        assert_eq!(world_from_mesh.transform_point3(Vec3::ZERO), translation);
    }
}

#[test]
fn t_zon_035_runs_at_zone_load_and_first_show() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = effects();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    assert_eq!(effects.objects.keys().copied().collect::<Vec<_>>(), [0, 3]);
    let instance = &effects.objects[&0].instance;
    assert_eq!(instance.life(), InstanceLife::Live);
    assert_eq!(instance.serial(), 1);
    assert_eq!(instance.placement.scale(), 2.0);
    assert!(instance.placement.direction().abs_diff_eq(Vec3::X, 1e-6));
    assert_eq!(effects.objects[&3].instance.serial(), 2);

    let camera = simulation_camera();
    effects.update(0.25, frame(&camera));
    assert_eq!(effects.objects[&3].instance.clock(), 0.25);
    objects
        .link(7, 91, 0, |_, _| {
            Some(ObjectMotion {
                visible: false,
                rate: 1.0,
                parts: &[],
            })
        })
        .unwrap();
    assert_eq!(objects.drain_effect_starts().count(), 0);
    objects.link(7, 91, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    let hidden = &effects.objects[&2].instance;
    assert_eq!(hidden.serial(), 3);
    assert_eq!(hidden.placement.position, Vec3::new(1.0, 0.0, -4.0));
    assert_eq!(hidden.clock(), 0.0);

    objects.unlink(7, 91);
    effects.update(0.5, frame(&camera));
    objects.link(7, 92, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    assert_eq!(effects.objects[&2].instance.serial(), 3);
    assert_eq!(effects.objects[&2].instance.clock(), 0.5);
    assert_eq!(effects.objects[&0].instance.clock(), 0.75);
}

// ZON-035 (Q-2001): an object effect's zone scale is its target scale. With `scale_by_target` it sizes the effect;
// without it the effect keeps its own size, and the plug scale stays 1 either way.
#[test]
fn q2001_zon_035_object_effect_scale_is_the_target_scale() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    for (flags, scale, applies) in [(1, 2.0, true), (0, 1.0, false)] {
        let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
        let mut effects = effects_with_flags(flags);
        effects.start_objects(objects.drain_effect_starts()).unwrap();
        let placement = effects.objects[&0].instance.placement;
        assert_eq!(placement.plug_scale, 1.0, "flags {flags}");
        assert_eq!(placement.target_scale, 2.0, "flags {flags}");
        assert_eq!(placement.scale(), scale, "flags {flags}");
        assert_eq!(placement.scale_applies(), applies, "flags {flags}");
    }
}

#[test]
fn zon_035_effect_tracks_placed_root_and_keeps_world_offset() {
    let mut zone = zone();
    zone.objects[0].scale = [2.0, 1.0, 1.0];
    let shape =
        ShapeAsset::from_slice(&shape_bytes_with_root_keys(Some([1.0, 0.0, 0.0, 3.0, 2.0, 0.0]))).unwrap();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = effects();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    let initial = &effects.objects[&0].instance;
    let serial = initial.serial();
    assert_eq!(initial.placement.position, Vec3::new(2.4, 0.0, -3.0));

    objects.advance(0, 1.0).unwrap();
    effects.sync_object_positions(&objects);
    effects.update(1.0, frame(&simulation_camera()));
    let effect = &effects.objects[&0].instance;
    assert_eq!(effect.placement.position, Vec3::new(4.4, 1.0, -3.0));
    assert_eq!(effect.serial(), serial);
    assert!(effect.placement.direction().abs_diff_eq(Vec3::X, 1e-6));
}

/// The placed objects' effects with WRN-052's clock, their board part starting `start` seconds into the effect.
fn clocked_effects(clock: ObjectEffectClock, start: f32) -> WorldEffects {
    let mut effects = effects();
    effects.object_clock = clock;
    let mut bundle = Effect::clone(&effects.bundles[FX]);
    bundle.parts[0].common.start_time = start;
    effects.bundles.insert(FX.into(), Arc::new(bundle));
    effects
}

/// Each placed object's effect, by object: its clock and whether its part has started.
fn object_clocks(effects: &WorldEffects) -> Vec<(usize, f32, bool)> {
    effects
        .objects
        .iter()
        .map(|(&index, object)| {
            let state = EffectState::of(&object.instance);
            (index, state.clock, state.active_parts > 0)
        })
        .collect()
}

/// WRN-052 (Q-1989): with `objects.effect_clock = "drawn"` an effect advances only on updates whose frame found its
/// object passing MESH-045 steps 1 and 2. One culled since the zone loaded is still at its start, its part unstarted,
/// when its object comes into view; it then advances while in view and freezes again when culled.
#[test]
fn q1989_wrn_052_drawn_clock_advances_only_while_the_object_passes_culling() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = clocked_effects(ObjectEffectClock::Drawn, 0.5);
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    let camera = simulation_camera();
    for _ in 0..4 {
        effects.note_object_culling(&objects, []);
        effects.update(0.25, frame(&camera));
    }
    assert_eq!(object_clocks(&effects), [(0, 0.0, false), (3, 0.0, false)]);

    // Object 0 comes into view: its effect starts from its beginning, the part at 0.5 s of in-view time.
    effects.note_object_culling(&objects, [0]);
    effects.update(0.25, frame(&camera));
    assert_eq!(object_clocks(&effects), [(0, 0.25, false), (3, 0.0, false)]);
    effects.note_object_culling(&objects, [0]);
    effects.update(0.25, frame(&camera));
    assert_eq!(object_clocks(&effects), [(0, 0.5, true), (3, 0.0, false)]);

    // Culled again, it freezes where it was.
    for _ in 0..3 {
        effects.note_object_culling(&objects, [3]);
        effects.update(0.25, frame(&camera));
    }
    assert_eq!(object_clocks(&effects), [(0, 0.5, true), (3, 0.75, true)]);
}

/// WRN-052: `always`, the default, advances every object's effect on every update, culled or not.
#[test]
fn q1989_wrn_052_always_clock_advances_culled_object_effects() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = clocked_effects(ObjectEffectClock::Always, 0.5);
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    let camera = simulation_camera();
    effects.note_object_culling(&objects, []);
    effects.update(0.25, frame(&camera));
    assert_eq!(object_clocks(&effects), [(0, 0.25, false), (3, 0.25, false)]);
    effects.note_object_culling(&objects, [3]);
    effects.update(0.25, frame(&camera));
    assert_eq!(object_clocks(&effects), [(0, 0.5, true), (3, 0.5, true)]);
}

/// WRN-052, ZON-031: with `drawn`, an object hidden by its link is skipped before culling, so its effect does not
/// advance even if listed as passing.
#[test]
fn q1989_wrn_052_drawn_clock_holds_a_hidden_objects_effect() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = clocked_effects(ObjectEffectClock::Drawn, 0.0);
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.link(7, 91, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    let camera = simulation_camera();
    effects.note_object_culling(&objects, [0, 2]);
    effects.update(0.25, frame(&camera));
    assert_eq!(effects.objects[&2].instance.clock(), 0.25);

    objects
        .link(7, 91, 0, |_, _| {
            Some(ObjectMotion {
                visible: false,
                rate: 1.0,
                parts: &[],
            })
        })
        .unwrap();
    assert!(!objects.objects()[2].is_visible());
    effects.note_object_culling(&objects, [0, 2]);
    effects.update(0.25, frame(&camera));
    assert_eq!(effects.objects[&2].instance.clock(), 0.25);
    assert_eq!(effects.objects[&0].instance.clock(), 0.5);
}

/// The placed objects' effects with WRN-052's clock, their board starting 0.5 s into the effect and turning at
/// 1.3 radians a second about +Y from then (a turning object effect).
fn turning_effects(clock: ObjectEffectClock) -> WorldEffects {
    let mut effects = clocked_effects(clock, 0.5);
    let mut bundle = Effect::clone(&effects.bundles[FX]);
    if let PartKind::Billboard(board) = &mut bundle.parts[0].kind {
        board.turn_rate = 1.3;
    }
    effects.bundles.insert(FX.into(), Arc::new(bundle));
    effects
}

/// `effects` started for the zone's objects, the server-owned object 2's once linked (event 7): objects 0, 2 and 3.
fn start_linked(effects: &mut WorldEffects, objects: &mut PlacedObjects<'_>) {
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.link(7, 91, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
}

/// Each placed object's effect, by object: its state (serial, clock, parts showing, random draws) and its draw seen
/// from `camera`, which shows its board's turn.
fn object_draws(effects: &WorldEffects, camera: &EffectCamera) -> Vec<(usize, EffectState, Vec<Primitive>)> {
    effects
        .objects
        .iter()
        .map(|(&index, object)| {
            let mut primitives = Vec::new();
            object.instance.draw(frame(camera), &mut primitives);
            (index, EffectState::of(&object.instance), primitives)
        })
        .collect()
}

/// REF-030 `[session.start] object_effect_time` (Q-2071): the replay's t = 0 restart of the placed objects' effects
/// at 1.5 s leaves each as 1.5 s of updates from the zone's load leave it (its clock, its part started at 0.5 s, its
/// random draws and its board turned by 1.3 × 1 radians, as drawn), with its own serial, however long the setup ran
/// it and whatever WRN-052's clock says (`drawn`, with the object culled). An object `time` gives no time keeps its
/// effect as it was.
#[test]
fn q2071_restarted_object_effects_stand_as_if_they_ran_the_time() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let camera = simulation_camera();
    // 1.5 s of the replay's 0.25 s steps from the zone's load.
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut ran = turning_effects(ObjectEffectClock::Always);
    start_linked(&mut ran, &mut objects);
    for _ in 0..6 {
        ran.update(0.25, frame(&camera));
    }
    let reference = object_draws(&ran, &camera);
    assert_eq!(
        reference
            .iter()
            .map(|(_, state, _)| (state.clock, state.active_parts))
            .collect::<Vec<_>>(),
        [(1.5, 1), (1.5, 1), (1.5, 1)]
    );

    // The replay's setup ran object 0's effect for 2.1 s; `drawn` held the others, all culled.
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = turning_effects(ObjectEffectClock::Drawn);
    start_linked(&mut effects, &mut objects);
    for _ in 0..7 {
        effects.note_object_culling(&objects, [0]);
        effects.update(0.3, frame(&camera));
    }
    effects.note_object_culling(&objects, []);
    let before = object_draws(&effects, &camera);
    assert!((before[0].1.clock - 2.1).abs() < 1e-5, "{before:?}");
    assert_ne!(before[0], reference[0]);
    assert_eq!(before[1].1.clock, 0.0);

    effects
        .restart_objects(|index| (index != 3).then_some(1.5), 0.25, frame(&camera))
        .unwrap();
    let after = object_draws(&effects, &camera);
    assert_eq!(after[0], reference[0], "object 0, run 2.1 s before");
    assert_eq!(after[1], reference[1], "object 2, never run before");
    assert_eq!(after[2], before[2], "object 3 was given no time");
    assert_eq!(
        after
            .iter()
            .map(|(index, state, _)| (*index, state.serial))
            .collect::<Vec<_>>(),
        before
            .iter()
            .map(|(index, state, _)| (*index, state.serial))
            .collect::<Vec<_>>(),
        "each keeps its own serial"
    );

    // From there the replay's frames run them by WRN-052's clock again: culled, they hold.
    effects.update(0.25, frame(&camera));
    assert_eq!(object_draws(&effects, &camera)[0].1.clock, 1.5);
}

/// Q-2071: the fit's advance runs the effects it picks the time more, as that many more updates do, whatever
/// WRN-052's clock says; the others hold. A time is split into equal updates no longer than the step.
#[test]
fn q2071_advanced_object_effects_run_the_time_more() {
    let zone = zone();
    let shape = ShapeAsset::from_slice(&shape_bytes()).unwrap();
    let camera = simulation_camera();
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut ran = turning_effects(ObjectEffectClock::Always);
    ran.start_objects(objects.drain_effect_starts()).unwrap();
    for _ in 0..4 {
        ran.update(0.25, frame(&camera));
    }
    let mut objects = PlacedObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = turning_effects(ObjectEffectClock::Drawn);
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    effects.note_object_culling(&objects, []);
    effects
        .advance_objects(|index| index == 3, 1.0, 0.25, frame(&camera))
        .unwrap();
    let (draws, reference) = (object_draws(&effects, &camera), object_draws(&ran, &camera));
    assert_eq!(draws.len(), 2);
    assert_eq!(draws[1], reference[1], "object 3");
    assert_eq!(draws[0].1.clock, 0.0, "object 0 was not picked");

    assert_eq!(effect_steps(1.5, 0.25).unwrap(), (6, 0.25));
    assert_eq!(effect_steps(1.0, 0.3).unwrap(), (4, 0.25));
    assert_eq!(effect_steps(0.0, 0.1).unwrap(), (0, 0.0));
    let (count, dt) = effect_steps(0.3, 0.1).unwrap();
    assert_eq!(count, 3);
    assert!((dt - 0.1).abs() < 1e-7);
    for (seconds, step) in [
        (-0.5, 0.1),
        (f32::NAN, 0.1),
        (f32::INFINITY, 0.1),
        (1.0, 0.0),
        (1.0, f32::NAN),
    ] {
        assert!(
            effect_steps(seconds, step).is_err(),
            "{seconds} s in steps of {step}"
        );
    }
    assert!(
        effects
            .restart_objects(|_| Some(-1.0), 0.25, frame(&camera))
            .is_err()
    );
}

/// WRN-052: the profile's `objects.effect_clock` takes `always` or `drawn`, defaults to `always` and refuses other
/// values.
#[test]
fn q1989_wrn_052_effect_clock_profile_key() {
    let load = |values: Option<&str>| {
        let parts = if values.is_some() {
            "[parts]\nvalues = ['objects']"
        } else {
            ""
        };
        let mut source = MemorySource::new().with(
            "profile/profile.toml",
            format!("name = 'object-clock-test'\nversion = '1.0.0'\nprofile_api = '3.0'\n{parts}"),
        );
        if let Some(values) = values {
            source.insert("profile/objects.toml", values);
        }
        Profile::load(
            &source,
            &engine::profile_schema().unwrap(),
            &engine::engine_tables().unwrap(),
        )
    };
    let clock = |values| ObjectEffectClock::from_profile(&load(values).unwrap());
    assert_eq!(clock(None), ObjectEffectClock::Always);
    assert_eq!(clock(Some("effect_clock = 'always'")), ObjectEffectClock::Always);
    assert_eq!(clock(Some("effect_clock = 'drawn'")), ObjectEffectClock::Drawn);
    for refused in ["'culled'", "'Drawn'", "true", "1"] {
        assert!(
            load(Some(&format!("effect_clock = {refused}"))).is_err(),
            "{refused}"
        );
    }
}

/// WRN-052 (Q-1989) through the objects' prepare: the effect clock counts the shown candidates that pass MESH-045
/// steps 1 and 2, including one whose shape sphere is in view while its part's sphere is not; a distance-culled
/// object and a hidden one in view do not count.
#[cfg(feature = "gpu")]
#[test]
fn q1989_wrn_052_shape_tests_alone_decide_the_drawn_clock() {
    let gpu = GpuDevice::headless().unwrap();
    let mut zone = zone();
    // 1.4 m outside the right frustum plane: inside the shape sphere (2 × 0.92 m), outside the part sphere (0.92 m).
    zone.objects[1].position = [3.23, 0.0, -3.0];
    let bytes = shape_bytes();
    let shape = ShapeAsset::from_slice(&bytes).unwrap();
    let mut meshes = MeshCache::new(gpu.clone(), MeshCacheConfig::default(), move |_| {
        Ok::<_, Infallible>(bytes.clone())
    })
    .unwrap();
    let mesh = meshes.load(SHAPE.parse().unwrap());
    meshes.finish(&mesh, LOAD_TIMEOUT).unwrap();
    let mut textures = TextureCache::new(gpu.clone(), TextureCacheConfig::default(), |_| {
        Ok::<_, Infallible>(Vec::new())
    })
    .unwrap();
    let shape = ShapeResources::new(shape, mesh, &mut textures).unwrap();
    let mut objects = ZoneObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = clocked_effects(ObjectEffectClock::Drawn, 0.0);
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.link(7, 91, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.unlink(7, 91);
    let camera = simulation_camera();
    let view = Camera::perspective(
        camera.eye,
        camera.look_at,
        Vec3::Y,
        camera.vertical_fov,
        1.0,
        camera.near,
        16.0,
    )
    .unwrap();
    objects
        .prepare(
            &gpu,
            view,
            Duration::ZERO,
            [CellRange::Inclusive; 2],
            ShapeRenderSettings::default(),
            &mut || 0,
        )
        .unwrap();
    assert_eq!(objects.drawable_indices(), [0]);
    assert_eq!(objects.shape_passed_indices(), [0, 1]);
    effects.note_object_culling(
        objects.placements(),
        objects.shape_passed_indices().iter().copied(),
    );
    effects.update(0.25, frame(&camera));
    let clocks = effects
        .objects
        .iter()
        .map(|(&index, object)| (index, object.instance.clock()))
        .collect::<Vec<_>>();
    assert_eq!(clocks, [(0, 0.25), (2, 0.0), (3, 0.0)]);
}

#[cfg(feature = "gpu")]
#[test]
fn t_wrn_11_blended_effect_draws_after_opaque_shapes_at_its_offset() {
    let gpu = GpuDevice::headless().unwrap();
    let zone = zone();
    let bytes = shape_bytes();
    let shape = ShapeAsset::from_slice(&bytes).unwrap();
    let mut meshes = MeshCache::new(gpu.clone(), MeshCacheConfig::default(), move |_| {
        Ok::<_, Infallible>(bytes.clone())
    })
    .unwrap();
    let mesh = meshes.load(SHAPE.parse().unwrap());
    meshes.finish(&mesh, LOAD_TIMEOUT).unwrap();
    let mut textures = TextureCache::new(gpu.clone(), TextureCacheConfig::default(), |_| {
        Ok::<_, Infallible>(Vec::new())
    })
    .unwrap();
    let shape = ShapeResources::new(shape, mesh, &mut textures).unwrap();
    let mut objects = ZoneObjects::new(&zone, |_| Some(&shape)).unwrap();
    let mut effects = effects();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.link(7, 91, 1, |_, _| None).unwrap();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    objects.unlink(7, 91);
    assert!(effects.objects.contains_key(&2));
    let camera = simulation_camera();
    let view = Camera::perspective(
        camera.eye,
        camera.look_at,
        Vec3::Y,
        camera.vertical_fov,
        1.0,
        camera.near,
        16.0,
    )
    .unwrap();
    objects
        .prepare(
            &gpu,
            view,
            Duration::ZERO,
            [CellRange::Inclusive; 2],
            ShapeRenderSettings::default(),
            &mut || 0,
        )
        .unwrap();
    assert_eq!(objects.drawable_indices(), [0, 1]);
    effects.update(0.125, frame(&camera));
    let mut primitives = Vec::new();
    effects.objects[&0].instance.draw(frame(&camera), &mut primitives);
    let [Primitive::Quad { vertices, .. }] = primitives.as_slice() else {
        panic!("expected one quad for the visible object");
    };
    let centre = (vertices[0].position + vertices[2].position) * 0.5;
    assert!(centre.abs_diff_eq(Vec3::new(0.4, 0.0, -3.0), 1e-6));
    let options = RenderOptions::default();
    let passes = untextured_passes();
    let mut renderer = ClassicRenderer::with_vertex_layout(&gpu, options, MeshVertexLayout::LAYOUT).unwrap();
    let target = renderer.create_target(SIZE).unwrap();
    let mut output = OffscreenTarget::with_device(&gpu, SIZE, options).unwrap();
    let mut render = |omit: bool, base: bool| -> RgbaImage {
        let scene = Scene {
            camera: view,
            ambient: [0.15; 3],
            fog: None,
            lighting: LightingSettings::default(),
        };
        let mut classic = renderer.begin_frame(scene, MaterialDefaults::default(), passes);
        let omit = if omit {
            [Omit::ObjectEffects].as_slice()
        } else {
            &[]
        };
        let mut draws = effects.prepare(&gpu, frame(&camera), &objects, omit);
        if base {
            objects.submit(&mut classic).unwrap();
        } else {
            let mut owners = Vec::new();
            objects
                .submit_with_effects(&mut classic, |owner, frame| {
                    owners.push(owner);
                    draws.submit_object(owner, frame)
                })
                .unwrap();
            assert_eq!(owners, [0, 1]);
            assert!(
                draws.placements.is_empty(),
                "prepared an effect for a hidden or culled owner"
            );
        }
        let clear = wgpu::Color::TRANSPARENT;
        let prepared = target.prepare(classic, clear, |_: ScenePass, _| {}).unwrap();
        output.render(clear, |pass| prepared.present(pass)).unwrap();
        output.read_back().unwrap()
    };
    let base = render(true, true);
    let omitted = render(true, false);
    let drawable = render(false, false);
    assert_eq!(base.rgba, omitted.rgba);
    assert_eq!(drawable.rgba, render(false, false).rgba);
    let pixel = |x: usize, y: usize| {
        let start = (y * SIZE.width as usize + x) * 4;
        start..start + 4
    };
    assert_ne!(
        base.rgba[pixel(48, 48)],
        drawable.rgba[pixel(48, 48)],
        "blended effect without depth testing draws over the later shape"
    );
    assert_ne!(
        base.rgba[pixel(56, 48)],
        drawable.rgba[pixel(56, 48)],
        "the effect must cover its own shape where no later shape overlaps"
    );
    assert_ne!(
        base.rgba[pixel(72, 48)],
        drawable.rgba[pixel(72, 48)],
        "visible owner effect must draw"
    );
}

/// WRN-052, FXF-011: a far object's additive billboard with depth testing on (state bits 0 and 1) is hidden by a
/// nearer opaque object in front of it, in either traversal order and with or without the shared transparent pass,
/// and still draws where nothing is in front. With bit 3 (`no_depth_test`) it draws over the nearer object.
#[cfg(feature = "gpu")]
#[test]
fn wrn_052_far_additive_object_effect_is_hidden_by_a_nearer_object() {
    let gpu = GpuDevice::headless().unwrap();
    let bytes = shape_bytes();
    let shape = ShapeAsset::from_slice(&bytes).unwrap();
    let mut meshes = MeshCache::new(gpu.clone(), MeshCacheConfig::default(), move |_| {
        Ok::<_, Infallible>(bytes.clone())
    })
    .unwrap();
    let mesh = meshes.load(SHAPE.parse().unwrap());
    meshes.finish(&mesh, LOAD_TIMEOUT).unwrap();
    let mut textures = TextureCache::new(gpu.clone(), TextureCacheConfig::default(), |_| {
        Ok::<_, Infallible>(Vec::new())
    })
    .unwrap();
    let shape = ShapeResources::new(shape, mesh, &mut textures).unwrap();
    let camera = simulation_camera();
    let view = Camera::perspective(
        camera.eye,
        camera.look_at,
        Vec3::Y,
        camera.vertical_fov,
        1.0,
        0.5,
        512.0,
    )
    .unwrap();
    let options = RenderOptions::default();
    let mut renderer = ClassicRenderer::with_vertex_layout(&gpu, options, MeshVertexLayout::LAYOUT).unwrap();
    let target = renderer.create_target(SIZE).unwrap();
    let mut output = OffscreenTarget::with_device(&gpu, SIZE, options).unwrap();
    let pixel = |image: &RgbaImage, x: usize, y: usize| -> [u8; 4] {
        let start = (y * SIZE.width as usize + x) * 4;
        image.rgba[start..start + 4].try_into().unwrap()
    };
    for (state, depth_test) in [(0b0000_0011, true), (0b0000_1011, false)] {
        for near_first in [true, false] {
            // The near object is 3 m in front of the camera; the effect's owner is 140 m behind it.
            let (near, far) = if near_first { (0, 1) } else { (1, 0) };
            let mut zone = zone();
            zone.objects.truncate(2);
            zone.objects[near].position = [0.0, 0.0, -3.0];
            zone.objects[far].position = [0.0, 0.0, -140.0];
            zone.object_effects = vec![PlacementEffect {
                object: far as u32,
                effect: FX.into(),
                offset: [0.0; 3],
                scale: 1.0,
                rotation: Quat::IDENTITY.to_array(),
            }];
            let mut objects = ZoneObjects::new(&zone, |_| Some(&shape)).unwrap();
            let mut part = board();
            part.common.state = state;
            part.common.src_factor = BlendFactor::One;
            part.common.dst_factor = BlendFactor::One;
            if let PartKind::Billboard(billboard) = &mut part.kind {
                // A 96 m square, about 30 px either side of the centre at 140 m; the near
                // triangle is about 10 px wide there.
                billboard.width = 96.0;
                billboard.height = 96.0;
            }
            let mut effects = effects();
            effects.bundles.insert(
                FX.into(),
                Arc::new(Effect {
                    life: 0.0,
                    speed: 0.0,
                    shake_delay: 0.0,
                    forward: 1,
                    flags: 1,
                    parts: vec![part],
                }),
            );
            effects.start_objects(objects.drain_effect_starts()).unwrap();
            objects
                .prepare(
                    &gpu,
                    view,
                    Duration::ZERO,
                    [CellRange::Inclusive; 2],
                    ShapeRenderSettings::default(),
                    &mut || 0,
                )
                .unwrap();
            assert_eq!(objects.drawable_indices(), [0, 1]);
            effects.update(0.125, frame(&camera));
            for shared in [false, true] {
                let passes = untextured_passes_shared(shared);
                let mut render = |omit: bool| -> RgbaImage {
                    let scene = Scene {
                        camera: view,
                        ambient: [0.15; 3],
                        fog: None,
                        lighting: LightingSettings::default(),
                    };
                    let mut classic = renderer.begin_frame(scene, MaterialDefaults::default(), passes);
                    let omit = if omit {
                        [Omit::ObjectEffects].as_slice()
                    } else {
                        &[]
                    };
                    let mut draws = effects.prepare(&gpu, frame(&camera), &objects, omit);
                    objects
                        .submit_with_effects(&mut classic, |owner, frame| draws.submit_object(owner, frame))
                        .unwrap();
                    draws.submit_other(&mut classic).unwrap();
                    let clear = wgpu::Color::TRANSPARENT;
                    let prepared = target.prepare(classic, clear, |_: ScenePass, _| {}).unwrap();
                    output.render(clear, |pass| prepared.present(pass)).unwrap();
                    output.read_back().unwrap()
                };
                let base = render(true);
                let drawn = render(false);
                let case =
                    format!("state {state:#04x}, near object first {near_first}, shared pass {shared}");
                assert_ne!(
                    pixel(&base, 48, 48)[3],
                    0,
                    "{case}: the near object covers the centre"
                );
                assert_eq!(
                    pixel(&base, 24, 48)[3],
                    0,
                    "{case}: nothing but the effect left of the near object"
                );
                assert_ne!(
                    pixel(&base, 24, 48),
                    pixel(&drawn, 24, 48),
                    "{case}: the effect draws where nothing is in front of it"
                );
                if depth_test {
                    assert_eq!(
                        pixel(&base, 48, 48),
                        pixel(&drawn, 48, 48),
                        "{case}: the far effect shows through the nearer object"
                    );
                } else {
                    assert_ne!(
                        pixel(&base, 48, 48),
                        pixel(&drawn, 48, 48),
                        "{case}: an effect without depth testing draws over the nearer object"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "gpu")]
#[test]
fn f05_t_fxr_05_beam_renders_its_width_and_height_at_both_times() {
    let gpu = GpuDevice::headless().unwrap();
    let options = RenderOptions::default();
    let mut renderer = ClassicRenderer::new(&gpu, options).unwrap();
    let target = renderer.create_target(SIZE).unwrap();
    let mut output = OffscreenTarget::with_device(&gpu, SIZE, options).unwrap();
    let mut camera = simulation_camera();
    camera.vertical_fov = std::f32::consts::FRAC_PI_2;
    let scene = Scene {
        camera: Camera::perspective(
            camera.eye,
            camera.look_at,
            Vec3::Y,
            camera.vertical_fov,
            1.0,
            0.1,
            16.0,
        )
        .unwrap(),
        ambient: [0.0; 3],
        fog: None,
        lighting: LightingSettings::default(),
    };
    let mut part = board();
    let PartKind::Billboard(beam) = &mut part.kind else {
        unreachable!();
    };
    beam.mode = BillboardMode::Upright;
    beam.width = 0.3;
    beam.height = 0.3;
    let passes = untextured_passes();
    let mut runtime = effects().runtime;
    for grow in [10.0, 12.0] {
        beam.grow = [0.0, grow];
        let mut instance = runtime
            .create_persistent(Arc::new(Effect {
                life: 0.0,
                speed: 0.0,
                shake_delay: 0.0,
                forward: 1,
                flags: 0,
                parts: vec![EffectPart {
                    common: part.common.clone(),
                    kind: PartKind::Billboard(*beam),
                }],
            }))
            .unwrap();
        instance.placement.position = Vec3::NEG_Z * 6.0;
        instance.placement.plug_scale = 1.0;
        instance.start();
        for age in [0.25, 0.5] {
            instance.update(0.125, frame(&camera), 60.0);
            instance.update(0.125, frame(&camera), 60.0);
            let mut primitives = Vec::new();
            instance.draw(frame(&camera), &mut primitives);
            let mut classic = renderer.begin_frame(scene, MaterialDefaults::default(), passes);
            EffectDraw
                .draw(&mut classic, &primitives, |_| None, |_| None)
                .unwrap();
            let clear = wgpu::Color::BLACK;
            let prepared = target.prepare(classic, clear, |_, _| {}).unwrap();
            output.render(clear, |pass| prepared.present(pass)).unwrap();
            let image = output.read_back().unwrap();
            // FXR-040 gives a full height of 0.3 + grow * age. At this depth the
            // camera projects 8 px/m and the quad is centred between pixel centres.
            let expected_height = 2 * ((0.3 + grow * age) * 4.0 + 0.5_f32).floor() as usize;
            let (pixels, _) = image.rgba.as_chunks::<4>();
            let stride = image.width as usize;
            let row = pixels
                .iter()
                .skip(image.height as usize / 2 * stride)
                .take(stride);
            let column = pixels.iter().skip(stride / 2).step_by(stride);
            assert_eq!(row.filter(|pixel| pixel[0] == 255).count(), 2);
            assert_eq!(column.filter(|pixel| pixel[0] == 255).count(), expected_height);
        }
    }
}

#[cfg(feature = "gpu")]
#[test]
fn f11_t_wrn_11_visible_placement_keeps_effect_when_its_mesh_lod_is_suppressed() {
    let gpu = GpuDevice::headless().unwrap();
    let mut zone = zone();
    zone.objects[0].position = [0.0, 0.0, -28.0];
    zone.objects[1].position = [30.0, 0.0, 0.0];
    zone.objects[2].position = zone.objects[0].position;
    // This effect would be in view if drawn without first culling its owner.
    zone.object_effects[2].offset = [0.0, 0.0, -48.0];
    let files = cs_testdata::build_files().unwrap();
    let source = Gltf::from_slice(&files["meshes/progressive.glb"]).unwrap();
    let mut doc = source.document().clone();
    let mut root = Node::default();
    root.children.push(0);
    root.extensions
        .insert(CS_SHAPE.into(), ShapeRoot::default().to_json());
    doc.nodes.push(root);
    doc.scenes[0].nodes = vec![1];
    doc.extensions_required.push(CS_SHAPE.into());
    doc.extensions_used.push(CS_SHAPE.into());
    let bytes = cs_formats::gltf::write_glb(&doc, source.bin()).unwrap();
    let shape = ShapeAsset::from_slice(&bytes).unwrap();
    let mut meshes = MeshCache::new(gpu.clone(), MeshCacheConfig::default(), move |_| {
        Ok::<_, Infallible>(bytes.clone())
    })
    .unwrap();
    let mesh = meshes.load(SHAPE.parse().unwrap());
    meshes.finish(&mesh, LOAD_TIMEOUT).unwrap();
    let mut textures = TextureCache::new(gpu.clone(), TextureCacheConfig::default(), move |id| {
        Ok::<_, Infallible>(files[id.as_str()].clone())
    })
    .unwrap();
    let shape = ShapeResources::new(shape, mesh, &mut textures).unwrap();
    textures.finish_pending(LOAD_TIMEOUT).unwrap();
    let mut objects = ZoneObjects::new(&zone, |_| Some(&shape)).unwrap();
    let camera = simulation_camera();
    let scene = Scene {
        camera: Camera::perspective(camera.eye, camera.look_at, Vec3::Y, 1.0, 1.0, 0.1, 40.0).unwrap(),
        ambient: [0.0; 3],
        fog: None,
        lighting: LightingSettings::default(),
    };
    objects
        .prepare(
            &gpu,
            scene.camera,
            Duration::ZERO,
            [CellRange::Inclusive; 2],
            ShapeRenderSettings {
                vertical_fov: 1.0,
                mesh: MeshProfileSettings {
                    min_opaque_indices: 3,
                },
                ..ShapeRenderSettings::default()
            },
            &mut || 0,
        )
        .unwrap();
    assert!(objects.drawable_indices().is_empty());
    assert_eq!(objects.effect_owner_indices().collect::<Vec<_>>(), [0]);
    let mut effects = effects();
    effects.start_objects(objects.drain_effect_starts()).unwrap();
    effects.update(0.125, frame(&camera));
    let mut effects = effects.prepare(&gpu, frame(&camera), &objects, &[]);
    let options = RenderOptions::default();
    let mut renderer = ClassicRenderer::with_vertex_layout(&gpu, options, MeshVertexLayout::LAYOUT).unwrap();
    let target = renderer.create_target(SIZE).unwrap();
    let mut output = OffscreenTarget::with_device(&gpu, SIZE, options).unwrap();
    let mut classic = renderer.begin_frame(scene, MaterialDefaults::default(), untextured_passes());
    objects
        .submit_with_effects(&mut classic, |index, frame| effects.submit_object(index, frame))
        .unwrap();
    assert_eq!(classic.stats().draw_calls, 1);
    let clear = wgpu::Color::BLACK;
    let prepared = target.prepare(classic, clear, |_, _| {}).unwrap();
    output.render(clear, |pass| prepared.present(pass)).unwrap();
    let image = output.read_back().unwrap();
    assert_eq!(image.rgba[(48 * 96 + 48) * 4..][..4], [255; 4]);
}

/// ENG-121, FXR-122: the effects figures count the live point and gameplay requests, and the requests refused at
/// the instance limit (`effects.max_instances`) by either.
#[test]
fn eng_121_effect_counts_include_gameplay_requests_and_their_refusals() {
    use cs_world::effects::{hit::EffectEntity, motion::Motion, request::Destination};

    struct NoEntities;

    impl EffectWorld for NoEntities {
        fn entity(&self, _id: u32) -> Option<EffectEntity> {
            None
        }
    }

    let source = MemorySource::new()
        .with(
            "profile/profile.toml",
            "name = 'fx-count-test'\nversion = '1.0.0'\nprofile_api = '3.0'\n[parts]\nvalues = ['effects']",
        )
        .with("profile/effects.toml", "max_instances = 16");
    let profile = Profile::load(
        &source,
        &engine::profile_schema().unwrap(),
        &engine::engine_tables().unwrap(),
    )
    .unwrap();
    let mut effects = effects();
    effects.gameplay = EffectRuntime::from_profile(42, &profile).unwrap();
    assert_eq!(effects.counts(), (0, 0));

    effects.place_point_effect(FX, Vec3::ZERO).unwrap();
    assert_eq!(effects.counts(), (1, 0));
    let bundle = Arc::clone(&effects.bundles[FX]);
    let request = EffectRequest {
        effect_id: 1,
        source: None,
        destination: Destination::Point(Vec3::ZERO),
        motion: Motion::Fixed,
        tag: None,
    };
    let camera = simulation_camera();
    let start = |effects: &mut WorldEffects| {
        effects.gameplay.start_bundle(
            Arc::clone(&bundle),
            request.clone(),
            &NoEntities,
            &camera,
            MotionSettings::default(),
        )
    };
    for _ in 0..16 {
        start(&mut effects).unwrap();
    }
    assert_eq!(effects.counts(), (17, 0));
    assert!(start(&mut effects).is_err(), "over the limit of 16");
    assert_eq!(effects.counts(), (17, 1));
    // An instance stopped at once no longer counts as live; the refusal still counts.
    effects.gameplay.request_mut(1).unwrap().stop(true);
    assert_eq!(effects.counts(), (16, 1));
}
