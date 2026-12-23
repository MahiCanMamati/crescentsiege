//! ENG-160 and ENG-161 on synthetic packages, drawn on the shared headless device.

use std::path::Path;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use cs_engine::scene::zones_for_release;

use std::num::NonZeroU64;

use cs_pack_core::{
    AssetEntry, BlobHash, BlobStore, Channel, ClientVersions, Limits, PackageAsset, PackageBuilder,
    ReleaseIdentity, ReleaseManifest, ReleasePackage, Role,
};
use semver::Version;
use tempfile::TempDir;
use time::OffsetDateTime;

use super::prepare::{PREPARE_THREAD, PrepareHook};
use super::*;
use crate::package::open_folder;

mod dressed;
mod glow_fallback;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// The host target: 64 pixels wide, so a row is exactly the copy alignment.
const TARGET: PixelSize = PixelSize {
    width: 64,
    height: 48,
};
const RECT: ViewportRect = ViewportRect {
    x: 16,
    y: 8,
    width: 40,
    height: 32,
};
/// The layouts' resolution: the windows are laid out at it and the picture scaled into `RECT`.
const UI_RESOLUTION: PixelSize = PixelSize {
    width: 120,
    height: 96,
};
const HUD_RESOLUTION: PixelSize = PixelSize {
    width: 800,
    height: 600,
};
const STEP: Duration = Duration::from_millis(50);
/// The longest a test waits for a load.
const WAIT: Duration = Duration::from_secs(60);
/// What the host target holds before a viewport draws into it.
const HOST: [u8; 4] = [255, 0, 255, 255];

fn folder(generate: fn(&Path) -> Result<(), Box<dyn std::error::Error>>) -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    generate(folder.path()).unwrap();
    folder
}

fn base(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    cs_testdata::generate(path)?;
    Ok(())
}

fn with_effects(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    cs_testdata::generate_with_capture_assets(path)?;
    Ok(())
}

fn config_for(package: OpenedPackage) -> ViewportConfig {
    let mut config = ViewportConfig::new(package, FORMAT).unwrap();
    config.render_settings.resolution = PixelSize::new(RECT.width, RECT.height);
    config
}

/// A viewport whose package is prepared.
fn viewport_for(package: OpenedPackage) -> Viewport {
    let gpu = GpuDevice::headless().unwrap();
    let mut viewport = Viewport::new(&gpu, config_for(package)).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    viewport
}

/// A packed release of the layout preview fixture (a front-end `login` window with text and an image), unsigned.
fn layout_release() -> (TempDir, OpenedPackage) {
    let dir = tempfile::tempdir().unwrap();
    let store = BlobStore::new(dir.path(), Limits::default());
    let mut builder = PackageBuilder::new(&store, "viewport.layouts".parse().unwrap(), Version::new(1, 0, 0));
    let assets = cs_testdata::front::layout_preview::assets().unwrap();
    for (id, kind, bytes) in &assets {
        builder
            .add_asset(PackageAsset {
                id: id.parse().unwrap(),
                kind: *kind,
                format: 1,
                role: Role::Client,
                bytes,
                already_compressed: false,
            })
            .unwrap();
    }
    let (manifest, manifest_hash) = builder.build().unwrap();
    let release = ReleaseManifest::new(
        ReleaseIdentity {
            realm: "viewport-test".parse().unwrap(),
            channel: Channel::default(),
            release: NonZeroU64::MIN,
        },
        OffsetDateTime::UNIX_EPOCH,
        vec![ReleasePackage {
            name: manifest.name().clone(),
            version: manifest.version().clone(),
            manifest_hash,
        }],
        ClientVersions {
            minimum: Version::new(0, 0, 0),
            recommended: Version::new(0, 0, 0),
        },
    )
    .unwrap();
    let channels = dir.path().join("channels");
    std::fs::create_dir_all(&channels).unwrap();
    std::fs::write(
        channels.join("live.release"),
        release.encode_zstd(&Limits::default()).unwrap(),
    )
    .unwrap();
    let opened = crate::package::open_unsigned(dir.path(), Channel::default(), Limits::default()).unwrap();
    (dir, opened)
}

fn viewport(folder: &Path) -> Viewport {
    viewport_for(open_folder(folder, Limits::default()).unwrap())
}

fn first_of(viewport: &Viewport, kind: AssetKind, prefix: &str) -> AssetId {
    viewport
        .resolver()
        .assets_for(Role::Both)
        .map(|asset| asset.entry())
        .find(|entry| entry.kind == kind && entry.id.as_str().starts_with(prefix))
        .map(|entry| entry.id.clone())
        .unwrap()
}

/// Lets the next update start the waiting subject's load and waits for it, as a host's frames would: the load's
/// failure, if it failed.
fn load(viewport: &mut Viewport) -> Result<(), ViewportError> {
    viewport.update(STEP)?;
    match viewport.wait_ready(WAIT) {
        ViewportState::Failed(error) => Err(error.clone()),
        ViewportState::Loading => panic!("the load did not finish in {WAIT:?}"),
        ViewportState::Ready | ViewportState::Empty => Ok(()),
    }
}

/// Loads `subject`, ticks it twice and draws it into the host rectangle; returns the host target's pixels.
fn show(viewport: &mut Viewport, subject: Subject) -> Vec<[u8; 4]> {
    viewport.set_subject(subject.clone());
    assert_eq!(viewport.state(), &ViewportState::Loading, "{subject:?}");
    load(viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready, "{subject:?}");
    viewport.update(STEP).unwrap();
    viewport.update(STEP).unwrap();
    let pixels = draw(viewport);
    assert_eq!(
        viewport.state(),
        &ViewportState::Ready,
        "{subject:?} after a draw"
    );
    pixels
}

/// Draws the viewport into `RECT` of a host target filled with `HOST` and reads the whole target back.
fn draw(viewport: &mut Viewport) -> Vec<[u8; 4]> {
    let gpu = GpuDevice::headless().unwrap();
    let device = gpu.device();
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("host target"),
        size: wgpu::Extent3d {
            width: TARGET.width,
            height: TARGET.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 1.0,
                    g: 0.0,
                    b: 1.0,
                    a: 1.0,
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    }));
    gpu.queue().submit([encoder.finish()]);
    viewport.render(&view, RECT).unwrap();

    let bytes = u64::from(TARGET.width * 4 * TARGET.height);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("host readback"),
        size: bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(TARGET.width * 4),
                rows_per_image: Some(TARGET.height),
            },
        },
        wgpu::Extent3d {
            width: TARGET.width,
            height: TARGET.height,
            depth_or_array_layers: 1,
        },
    );
    let (sender, mapped) = mpsc::channel();
    encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |status| {
        let _ = sender.send(status);
    });
    let submission = gpu.queue().submit([encoder.finish()]);
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(10)),
        })
        .unwrap();
    mapped.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    let range = buffer.slice(..).get_mapped_range().unwrap();
    let (pixels, _) = range.as_chunks::<4>();
    pixels.to_vec()
}

fn inside(index: usize) -> bool {
    let (x, y) = ((index as u32) % TARGET.width, (index as u32) / TARGET.width);
    (RECT.x..RECT.x + RECT.width).contains(&x) && (RECT.y..RECT.y + RECT.height).contains(&y)
}

/// The host's pixels outside the rectangle are kept; inside it the subject is drawn, not flat.
fn assert_drawn(pixels: &[[u8; 4]], what: &str) {
    let (rect, outside): (Vec<_>, Vec<_>) = pixels.iter().enumerate().partition(|(index, _)| inside(*index));
    assert!(
        outside.iter().all(|(_, pixel)| **pixel == HOST),
        "{what}: the viewport drew outside its rectangle"
    );
    assert!(
        rect.iter().all(|(_, pixel)| **pixel != HOST),
        "{what}: the viewport left part of its rectangle undrawn"
    );
    assert!(
        rect.iter().any(|(_, pixel)| **pixel != *rect[0].1),
        "{what}: the rectangle is flat"
    );
}

// ENG-160: a model, a character assembled from a look and posed by a clip, and a turned character each reach Ready
// and draw into the host's rectangle only; a pose change and a turn change the picture.
#[test]
fn eng_160_a_model_and_a_character_look_reach_ready_and_draw_in_the_host_rectangle() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    assert_eq!(viewport.state(), &ViewportState::Empty);

    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    let model = show(&mut viewport, Subject::Model(mesh.clone()));
    assert_drawn(&model, "model");
    assert!(viewport.bounds().is_some());

    let hero: AssetId = "characters/hero/hero.cschr".parse().unwrap();
    let mut look = Look::new(hero);
    look.parts = vec![("head".to_owned(), None)];
    look.plugs = vec![("right_hand".to_owned(), false)];
    look.clip = Some(Clip::Index(1));
    let posed = show(&mut viewport, Subject::Character(look.clone()));
    assert_drawn(&posed, "character");
    let Some(Preview::Character(character)) = viewport.object().map(|object| &object.preview) else {
        panic!("the look did not load as a character");
    };
    assert_eq!(character.main(), 1, "the look's clip is not playing");

    viewport.set_heading(std::f32::consts::FRAC_PI_2);
    assert_ne!(
        draw(&mut viewport),
        posed,
        "turning the character kept the picture"
    );

    look.clip = Some(Clip::Name("no such clip".to_owned()));
    viewport.set_subject(Subject::Character(look));
    load(&mut viewport).unwrap_err();
    assert!(matches!(
        viewport.state(),
        ViewportState::Failed(ViewportError::Load(_))
    ));
}

fn rigid_hero(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    cs_testdata::generate(path)?;
    std::fs::write(path.join("characters/hero/hero.csclips"), "clip = []\n")?;
    Ok(())
}

// ENG-160, ENT-056: a character whose clip table is empty (a rigid character) reaches Ready and draws in its rest
// pose, as a look with no clip named.
#[test]
fn eng_160_a_character_with_an_empty_clip_table_reaches_ready_in_its_rest_pose() {
    let folder = folder(rigid_hero);
    let mut viewport = viewport(folder.path());
    let hero: AssetId = "characters/hero/hero.cschr".parse().unwrap();
    let pixels = show(&mut viewport, Subject::Character(Look::new(hero)));
    assert_drawn(&pixels, "a rigid character");
    let Some(Preview::Character(character)) = viewport.object().map(|object| &object.preview) else {
        panic!("the look did not load as a character");
    };
    assert!(
        character.clips().clips().is_empty(),
        "the fixture's clip table is not empty"
    );
}

// ENG-160: a zone reaches Ready from a camera the host gives and along ENG-013's fly-through, whose camera moves
// each update; the host moves the camera and changes the resolution between frames.
#[test]
fn eng_160_a_zone_reaches_ready_from_a_camera_and_along_a_fly_through() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let mut camera = Camera {
        target: Vec3::new(10.0, 2.0, 10.0),
        ..Camera::default()
    };
    camera.toggle_mode();
    let pixels = show(
        &mut viewport,
        Subject::Zone {
            id: 1,
            view: ZoneView::Camera(camera.clone()),
        },
    );
    assert_drawn(&pixels, "zone");
    assert_eq!(viewport.world().map(WorldScene::id), Some(1));
    assert_eq!(
        viewport.camera().position,
        camera.position,
        "the host's camera was not used"
    );

    viewport.orbit(0.5, 0.0);
    viewport.set_resolution(PixelSize::new(20, 16));
    viewport.update(STEP).unwrap();
    assert_drawn(&draw(&mut viewport), "zone at another resolution");

    viewport.set_subject(Subject::Zone {
        id: 2,
        view: ZoneView::FlyThrough { frames: 8 },
    });
    load(&mut viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    // Each update moves the camera one frame along the path: no two of the 8 frames share a position.
    let mut positions = Vec::new();
    for _ in 0..8 {
        viewport.update(STEP).unwrap();
        positions.push(viewport.camera().position);
    }
    for (index, position) in positions.iter().enumerate() {
        assert!(
            !positions[..index].contains(position),
            "the fly-through camera did not move at update {index}: {positions:?}"
        );
    }
    assert_drawn(&draw(&mut viewport), "fly-through");
}

// ENG-160: an effect reaches Ready and plays in a loop: updated past several of its lives, it is still drawn.
#[test]
fn eng_160_an_effect_reaches_ready_and_loops() {
    let folder = folder(with_effects);
    let mut viewport = viewport(folder.path());
    let effect: AssetId = "fx/boards.cseffect".parse().unwrap();
    viewport.set_camera(Camera {
        target: Vec3::new(0.0, 1.0, 0.0),
        ..Camera::default()
    });
    let empty = {
        viewport.set_subject_keep_camera(Subject::Model(first_of(&viewport, AssetKind::Mesh, "meshes/")));
        viewport.clear();
        draw(&mut viewport)
    };
    viewport.set_subject_keep_camera(Subject::Effect(effect));
    load(&mut viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    let mut drawn = 0;
    let mut restarts = 0;
    let mut clocks = Vec::new();
    for _ in 0..200 {
        viewport.update(STEP).unwrap();
        let Scene::Effect(effect) = &viewport.scene else {
            panic!("not an effect scene");
        };
        let now = effect.scene.effects.clocks();
        restarts += now
            .iter()
            .zip(&clocks)
            .filter(|(now, before)| now < before)
            .count();
        clocks = now;
        if draw(&mut viewport) != empty {
            drawn += 1;
        }
    }
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(
        restarts >= 5,
        "the effect started again only {restarts} times in 10 s"
    );
    assert!(drawn > 150, "the effect was drawn in only {drawn} of 200 frames");
}

/// The synthetic package's mesh part shape.
const EFFECT_SHAPE: &str = "meshes/shape_banner.glb";

/// Writes `parts` as the effect `id` (life 0: it plays until stopped) into the folder package at `folder`.
fn write_effect(folder: &Path, id: &str, life: f32, parts: Vec<cs_formats::effect::EffectPart>) -> AssetId {
    let bytes = cs_formats::effect::write(&cs_formats::effect::Effect {
        life,
        speed: 0.0,
        shake_delay: 0.0,
        forward: 1,
        flags: 0,
        parts,
    })
    .unwrap();
    let path = folder.join(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    id.parse().unwrap()
}

fn effect_common(offset: [f32; 3], life: f32, frame: Option<&str>) -> cs_formats::effect::PartCommon {
    cs_formats::effect::PartCommon {
        state: 0b0001_0011,
        src_factor: cs_formats::mesh::BlendFactor::SrcAlpha,
        dst_factor: cs_formats::mesh::BlendFactor::InvSrcAlpha,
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
        frames: frame.map_or_else(Vec::new, |frame| vec![Some(frame.into())]),
    }
}

/// A mesh part of the synthetic banner shape at `offset`, scaled by `scale`, live until stopped.
fn effect_mesh_part(offset: [f32; 3], scale: f32) -> cs_formats::effect::EffectPart {
    cs_formats::effect::EffectPart {
        common: effect_common(offset, 0.0, None),
        kind: cs_formats::effect::PartKind::Mesh(cs_formats::effect::MeshPart {
            shape: EFFECT_SHAPE.into(),
            shape_rate: 12.0,
            flags: 0,
            face_camera: cs_formats::effect::FaceCamera::None,
            uv_scroll: [0.0; 2],
            base_scale: [scale; 3],
            grow: [0.0; 3],
            grow_acceleration: [0.0; 3],
        }),
    }
}

/// The camera `viewport`'s camera becomes when framed on `bounds`.
fn framed_on(viewport: &Viewport, bounds: Aabb) -> Camera {
    let mut camera = viewport.camera().clone();
    camera.frame_bounds(bounds);
    camera
}

// ENG-160: an effect subject is framed by what its loop draws. A mesh part raised and set off-centre, larger than the
// default 2 m box and live until stopped (life 0 everywhere, so the loop is the fixed sampling window): after its
// load the camera frames the effect's bounds, which `bounds` returns and which hold every placed shape box the shown
// effect draws.
#[test]
fn eng_160_an_effect_subject_is_framed_by_what_its_loop_draws() {
    let folder = folder(with_effects);
    let effect = write_effect(
        folder.path(),
        "fx/raised_mesh.cseffect",
        0.0,
        vec![effect_mesh_part([5.0, 6.0, -4.0], 6.0)],
    );
    let shape =
        cs_formats::shape::ShapeAsset::from_slice(&std::fs::read(folder.path().join(EFFECT_SHAPE)).unwrap())
            .unwrap();
    let mut viewport = viewport(folder.path());
    let empty = {
        viewport.set_subject_keep_camera(Subject::Model(first_of(&viewport, AssetKind::Mesh, "meshes/")));
        viewport.clear();
        draw(&mut viewport)
    };
    viewport.set_subject(Subject::Effect(effect));
    load(&mut viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert_eq!(viewport.effect_visibility(), Some(EffectVisibility::Visible));
    let bounds = viewport.bounds().expect("an effect subject has bounds");
    assert_ne!(bounds, default_bounds());
    assert_eq!(viewport.camera(), &framed_on(&viewport, bounds));
    let mut meshes = 0;
    for _ in 0..40 {
        viewport.update(STEP).unwrap();
        let Scene::Effect(subject) = &viewport.scene else {
            panic!("not an effect scene");
        };
        for primitive in subject.scene.effects.primitives() {
            let cs_world::effects::Primitive::MeshPart {
                part,
                world_from_mesh,
                ..
            } = primitive
            else {
                continue;
            };
            meshes += 1;
            let mesh = &shape.mesh_asset().meshes()[shape.parts()[part].mesh];
            for corner in 0..8_usize {
                let local = Vec3::new(
                    [mesh.bounds.min[0], mesh.bounds.max[0]][corner & 1],
                    [mesh.bounds.min[1], mesh.bounds.max[1]][(corner >> 1) & 1],
                    [mesh.bounds.min[2], mesh.bounds.max[2]][(corner >> 2) & 1],
                );
                let world = world_from_mesh.transform_point3(local);
                assert!(
                    bounds.min.cmple(world + 1e-3).all() && bounds.max.cmpge(world - 1e-3).all(),
                    "{bounds:?} does not hold the drawn corner {world}"
                );
            }
        }
    }
    assert!(meshes > 0, "the effect drew no mesh part");
    assert_ne!(draw(&mut viewport), empty, "the framed effect drew nothing");
    // Framing the subject again frames the same bounds.
    viewport.orbit(0.5, 0.2);
    viewport.frame_subject().unwrap();
    assert_eq!(viewport.camera(), &framed_on(&viewport, bounds));
}

// ENG-160: an effect framed from far away (a large mesh part) still draws its small particle emitter's particles: the
// preview does not thin particles with the camera distance (FXR-032).
#[test]
fn eng_160_an_effect_framed_from_far_still_draws_its_particles() {
    let folder = folder(with_effects);
    let particles = cs_formats::effect::EffectPart {
        common: effect_common([0.0, 1.0, 0.0], 0.0, Some("textures/seq_frame_0.ktx2")),
        kind: cs_formats::effect::PartKind::Particle(cs_formats::effect::ParticlePart {
            max_particles: 8,
            burst: 2,
            emit_kind: cs_formats::effect::EmitKind::Spread,
            flags: 0,
            size_min: 0.1,
            size_max: 0.2,
            life_min: 0.5,
            life_max: 0.5,
            box_min: [-0.1; 3],
            box_max: [0.1; 3],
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
    let effect = write_effect(
        folder.path(),
        "fx/wide_mesh_and_sparks.cseffect",
        0.0,
        vec![effect_mesh_part([0.0, 1.0, 0.0], 40.0), particles],
    );
    let mut viewport = viewport(folder.path());
    viewport.set_subject(Subject::Effect(effect));
    load(&mut viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    let distance = viewport.camera().eye().length();
    assert!(
        distance > 30.0,
        "the camera is only {distance} m from the effect: no thinning to test"
    );
    let mut most = 0;
    for _ in 0..10 {
        viewport.update(STEP).unwrap();
        let Scene::Effect(subject) = &viewport.scene else {
            panic!("not an effect scene");
        };
        let count = subject
            .scene
            .effects
            .primitives()
            .iter()
            .filter(|primitive| primitive.is_particle())
            .count();
        most = most.max(count);
    }
    assert!(most > 0, "no particle drew with the camera {distance} m away");
}

// ENG-160: an effect that draws nothing in its loop (its only part stays at alpha 0) is Ready, frames the default box
// and says why, as a value the host can show.
#[test]
fn eng_160_an_effect_that_draws_nothing_frames_the_default_box_and_says_why() {
    let folder = folder(with_effects);
    let faint = cs_formats::effect::EffectPart {
        common: cs_formats::effect::PartCommon {
            fade_in: 1000.0,
            ..effect_common([3.0, 0.0, 3.0], 1.0, Some("textures/seq_frame_2.ktx2"))
        },
        kind: cs_formats::effect::PartKind::Ground(cs_formats::effect::GroundPart {
            size: [6.0; 2],
            grow: [0.0; 2],
            lift: 0.0,
            flags: 0,
        }),
    };
    let effect = write_effect(folder.path(), "fx/faint.cseffect", 0.5, vec![faint]);
    let mut viewport = viewport(folder.path());
    viewport.set_camera(Camera {
        target: Vec3::new(20.0, 5.0, 0.0),
        distance: 50.0,
        ..Camera::default()
    });
    viewport.set_subject(Subject::Effect(effect));
    load(&mut viewport).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    let Some(EffectVisibility::NothingDrawn(reason)) = viewport.effect_visibility() else {
        panic!("the note is {:?}", viewport.effect_visibility());
    };
    assert_eq!(reason, NothingDrawn::NothingVisible);
    assert!(!reason.to_string().is_empty());
    assert_eq!(viewport.bounds(), Some(default_bounds()));
    assert_eq!(viewport.camera(), &framed_on(&viewport, default_bounds()));
    viewport.update(STEP).unwrap();
    // A model subject has no note.
    viewport.set_subject(Subject::Model(first_of(&viewport, AssetKind::Mesh, "meshes/")));
    load(&mut viewport).unwrap();
    assert_eq!(viewport.effect_visibility(), None);
}

// ENG-160: a layout window of a packed release and the HUD set of the default layout set reach Ready at a
// resolution and UI scale and are laid out again when the resolution changes.
#[test]
fn eng_160_a_layout_window_and_the_hud_set_reach_ready() {
    let (_store, release) = layout_release();
    let mut viewport = viewport_for(release);
    viewport.set_resolution(UI_RESOLUTION);
    let window = show(
        &mut viewport,
        Subject::LayoutWindow {
            window: "login".to_owned(),
            set: None,
            ui_scale: Some(1.0),
        },
    );
    assert_drawn(&window, "layout window");
    viewport.set_subject(Subject::LayoutWindow {
        window: "no_such_window".to_owned(),
        set: None,
        ui_scale: None,
    });
    load(&mut viewport).unwrap_err();
    assert!(matches!(
        viewport.state(),
        ViewportState::Failed(ViewportError::Missing(_))
    ));

    let folder = folder(cs_testdata::smoke::generate);
    let mut viewport = self::viewport(folder.path());
    viewport.set_resolution(HUD_RESOLUTION);
    let hud = show(
        &mut viewport,
        Subject::HudSet {
            set: None,
            ui_scale: Some(1.0),
            all_windows: true,
        },
    );
    assert_drawn(&hud, "HUD set");
    viewport.set_resolution(PixelSize::new(1024, 768));
    let resized = draw(&mut viewport);
    assert_drawn(&resized, "HUD set at another resolution");
    assert_ne!(resized, hud, "the HUD set was not laid out again");
    assert_eq!(viewport.state(), &ViewportState::Ready);
}

// ENG-160 (Q-2220): the HUD subject draws, by default, only the windows the client shows on entering the world with
// no input (`WindowRole::entry_set`, the code the client's world entry uses), by window ID: the bars, task bar, hot
// keys, chat and info box, and no exit menu, world map or help; `all_windows` draws every HUD window the registry
// names.
#[test]
fn eng_160_q2220_the_hud_subject_draws_the_world_entry_set_by_default() {
    use cs_profile::engine::hud::WindowRole;
    let folder = folder(cs_testdata::smoke::generate);
    let mut viewport = self::viewport(folder.path());
    viewport.set_resolution(HUD_RESOLUTION);
    let subject = |all_windows| Subject::HudSet {
        set: None,
        ui_scale: Some(1.0),
        all_windows,
    };
    // The smoke release's window art draws nothing visible of its own (its full set draws only through the
    // minimap, which HUD-150 leaves out at entry here), so the entry set is checked by window ID, and against the
    // whole set's picture.
    let entry = show(&mut viewport, subject(false));
    let drawn = viewport.layout_windows().unwrap().to_vec();
    for name in ["hp_bar", "task_bar", "chat"] {
        assert!(
            drawn.iter().any(|window| window == name),
            "{name} missing from {drawn:?}"
        );
    }
    for name in ["exit_menu", "world_map", "help", "command_list"] {
        assert!(
            !drawn.iter().any(|window| window == name),
            "{name} drawn in {drawn:?}"
        );
    }

    let all = show(&mut viewport, subject(true));
    assert_drawn(&all, "the whole HUD set");
    let every = viewport.layout_windows().unwrap().to_vec();
    // The entry set, by window ID, of the windows the registry names (every one `all_windows` draws).
    let expected: Vec<String> = WindowRole::entry_set(&viewport.assets().unwrap().profile.profile, true)
        .into_iter()
        .map(|role| role.name().to_owned())
        .filter(|name| every.contains(name))
        .collect();
    assert_eq!(drawn, expected);
    assert!(every.len() > drawn.len(), "{every:?} vs {drawn:?}");
    assert!(drawn.iter().all(|window| every.contains(window)));
    assert_ne!(all, entry, "all_windows drew the same picture");
}

/// Window `name`'s tree as the layout subject shown last drew it.
fn drawn_tree(viewport: &Viewport, name: &str) -> cs_ui::tree::UiTree {
    match &viewport.scene {
        Scene::Layout(layout) => layout.drawn_tree(name).unwrap(),
        _ => panic!("no layout subject is shown"),
    }
}

/// Gives the smoke release in `folder` a hot-key bar of two layout groups side by side, `group_a` and then
/// `group_b` to its right (each a copy of the bar's controls), its layout rows naming them, and
/// `hotkeys.window.start_layout = start`.
fn two_group_hotkeys(folder: &Path, start: u8) {
    use cs_formats::layout::{self, LayoutNode, NodeKind};
    fn shift(node: &mut LayoutNode, dx: i32) {
        let [l, t, r, b] = node.rect;
        node.rect = [l + dx, t, r + dx, b];
        node.children.iter_mut().for_each(|child| shift(child, dx));
    }
    let path = folder.join("ui/smoke/hotkeys.cslayout");
    let mut bar = layout::read(&std::fs::read(&path).unwrap()).unwrap();
    let controls = std::mem::take(&mut bar.root.children);
    let [l, _, r, _] = bar.root.rect;
    let width = r - l;
    bar.root.children = [("group_a", 0), ("group_b", width)]
        .map(|(id, dx)| {
            let mut group = LayoutNode {
                kind: NodeKind::Window { styles: vec![] },
                id: id.to_owned(),
                children: controls.clone(),
                ..bar.root.clone()
            };
            shift(&mut group, dx);
            group
        })
        .into();
    bar.root.rect[2] += width;
    std::fs::write(&path, layout::write(&bar).unwrap()).unwrap();
    let path = folder.join("profile/skills.toml");
    let skills = std::fs::read_to_string(&path).unwrap();
    let row = "{slots=['slot_0'],icons=[],names=[],counts=[],page='page'}";
    assert!(skills.contains(row), "{skills}");
    let rows = ["group_a", "group_b"]
        .map(|group| format!("{{group='{group}',slots=['slot_0'],icons=[],names=[],counts=[],page='page'}}"))
        .join(",");
    let skills = skills.replace(&format!("[{row}]"), &format!("[{rows}]")).replace(
        "[hotkeys.window]\n",
        &format!("[hotkeys.window]\nstart_layout={start}\n"),
    );
    std::fs::write(&path, skills).unwrap();
}

// ENG-160, SKC-036 (Q-2226): each HUD window shows what world entry gives it without game data, so the hot-key bar
// shows only the group of `hotkeys.window.start_layout`, as the client's world entry does (the shared
// `hotkey_bar::layout_groups`), in the default and the `all_windows` picture; changing the setting changes the
// group. A single layout window keeps its layout defaults.
// Q-2226
#[test]
fn eng_160_q2226_the_hud_subject_shows_only_the_hot_key_start_group() {
    let hidden =
        |tree: &cs_ui::tree::UiTree, group: &str| tree.node(tree.find([group]).unwrap()).unwrap().hidden;
    for start in [0_u8, 1] {
        let folder = folder(cs_testdata::smoke::generate);
        two_group_hotkeys(folder.path(), start);
        let mut viewport = self::viewport(folder.path());
        viewport.set_resolution(HUD_RESOLUTION);
        for all_windows in [false, true] {
            show(
                &mut viewport,
                Subject::HudSet {
                    set: None,
                    ui_scale: Some(1.0),
                    all_windows,
                },
            );
            assert!(
                viewport
                    .layout_windows()
                    .unwrap()
                    .iter()
                    .any(|name| name == "hotkeys")
            );
            let tree = drawn_tree(&viewport, "hotkeys");
            let state = [hidden(&tree, "group_a"), hidden(&tree, "group_b")];
            let expected = [start != 0, start != 1];
            assert_eq!(state, expected, "start_layout={start} all_windows={all_windows}");
        }
        show(
            &mut viewport,
            Subject::LayoutWindow {
                window: "hotkeys".to_owned(),
                set: None,
                ui_scale: Some(1.0),
            },
        );
        let tree = drawn_tree(&viewport, "hotkeys");
        assert_eq!(
            [hidden(&tree, "group_a"), hidden(&tree, "group_b")],
            [false, false],
            "the layout window lost its layout defaults"
        );
    }
}

// ENG-160, SKC-036 (Q-2227): the HUD subject places an anchored hot-key bar where world entry places it, on the
// shown group's rectangle (cs-ui's `anchor_preview_group`, the rule of the client's `anchor_displayed_group`): the
// smoke bar is anchored top-right, so the shown group, left or right in the layout, sits at the screen's top-right
// corner and the window's region is that group's. A single layout window keeps its layout's placement.
// Q-2227
#[test]
fn eng_160_q2227_the_hud_subject_places_an_anchored_hot_key_bar_on_its_shown_group() {
    let rect = |tree: &cs_ui::tree::UiTree, id: Option<&str>| {
        let node = id.map_or_else(|| tree.root(), |id| tree.find([id])).unwrap();
        tree.node(node).unwrap().rect
    };
    for (start, shown) in [(0_u8, "group_a"), (1, "group_b")] {
        let folder = folder(cs_testdata::smoke::generate);
        two_group_hotkeys(folder.path(), start);
        let mut viewport = self::viewport(folder.path());
        viewport.set_resolution(HUD_RESOLUTION);
        show(
            &mut viewport,
            Subject::HudSet {
                set: None,
                ui_scale: Some(1.0),
                all_windows: false,
            },
        );
        let tree = drawn_tree(&viewport, "hotkeys");
        let group = rect(&tree, Some(shown));
        assert_eq!(
            [group[1], group[2]],
            [0, HUD_RESOLUTION.width as i32],
            "start_layout={start}: {group:?}"
        );
        assert_eq!(rect(&tree, None), group, "start_layout={start}");
        show(
            &mut viewport,
            Subject::LayoutWindow {
                window: "hotkeys".to_owned(),
                set: None,
                ui_scale: Some(1.0),
            },
        );
        let whole = drawn_tree(&viewport, "hotkeys");
        assert_ne!(
            rect(&whole, None),
            group,
            "the layout window took the group's region"
        );
    }
}

// ENG-160 (Q-2227): the `hides_others` style is read as `cs-client` reads it, so a window whose layout file's root
// sets it (here the smoke skill window, whose registry entry does not) is drawn first too, after the world map as
// the role order has them.
// Q-2227
#[test]
fn eng_160_q2227_a_layout_file_s_own_hides_others_style_draws_it_first() {
    use cs_formats::layout::{self, NodeKind, WindowStyle};
    let folder = folder(cs_testdata::smoke::generate);
    let path = folder.path().join("ui/smoke/skills.cslayout");
    let mut skills = layout::read(&std::fs::read(&path).unwrap()).unwrap();
    skills.root.kind = NodeKind::Window {
        styles: vec![WindowStyle::HidesOthers],
    };
    std::fs::write(&path, layout::write(&skills).unwrap()).unwrap();
    let mut viewport = self::viewport(folder.path());
    viewport.set_resolution(HUD_RESOLUTION);
    show(
        &mut viewport,
        Subject::HudSet {
            set: None,
            ui_scale: Some(1.0),
            all_windows: true,
        },
    );
    let drawn = viewport.layout_windows().unwrap().to_vec();
    let registry = match &viewport.scene {
        Scene::Layout(scene) => scene.registry().clone(),
        _ => panic!("no layout subject is shown"),
    };
    assert!(
        !registry
            .get("skills")
            .unwrap()
            .styles
            .contains(&WindowStyle::HidesOthers)
    );
    assert_eq!(drawn[..2], ["world_map", "skills"], "{drawn:?}");
    assert!(
        drawn[2..]
            .iter()
            .all(|name| name != "skills" && name != "world_map")
    );
}

/// Writes a 1-by-1 opaque texture of `rgba` at `id` in the folder package at `folder`.
fn write_swatch(folder: &Path, id: &str, rgba: [u8; 4]) {
    use cs_formats::texture;
    let bytes = texture::write(&texture::WriteTexture {
        info: texture::TextureInfo {
            width: 1,
            height: 1,
            shape: texture::TextureShape::D2,
            payload: texture::Payload::Native(texture::PixelFormat::Rgba8),
            color_space: texture::ColorSpace::Srgb,
            color_primaries: 1,
            premultiplied_alpha: false,
            metadata: Default::default(),
        },
        supercompression: texture::Supercompression::None,
        levels: &[&rgba],
        global_data: &[],
    })
    .unwrap();
    let path = folder.join(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

// ENG-160 (Q-2226): in the `all_windows` picture the windows whose registry entry has the `hides_others` style (the
// smoke release's world map) are drawn first, behind the rest, the order otherwise kept; `layout_windows` names
// them in that draw order. The world map here is one opaque picture over the whole screen, and the minimap, drawn
// after it, still shows over it.
// Q-2226
#[test]
fn eng_160_q2226_hiding_windows_are_drawn_first_in_the_whole_hud_set() {
    use cs_formats::layout::{self, LayoutNode, NodeKind, WindowStyle};
    use cs_profile::engine::hud::WindowRole;
    let folder = folder(cs_testdata::smoke::generate);
    write_swatch(folder.path(), "ui/test/cover.ktx2", [200, 30, 40, 255]);
    let path = folder.path().join("ui/smoke/world_map.cslayout");
    let mut map = layout::read(&std::fs::read(&path).unwrap()).unwrap();
    let cover = LayoutNode {
        kind: NodeKind::Image {
            texture: Some("ui/test/cover.ktx2".to_owned()),
            uv: [0.0, 0.0, 1.0, 1.0],
            animated: false,
            fps: 0.0,
        },
        id: "img_cover".to_owned(),
        children: Vec::new(),
        hidden: false,
        ..map.root.clone()
    };
    map.root.children.insert(0, cover);
    std::fs::write(&path, layout::write(&map).unwrap()).unwrap();

    let mut viewport = self::viewport(folder.path());
    viewport.set_resolution(HUD_RESOLUTION);
    let all = show(
        &mut viewport,
        Subject::HudSet {
            set: None,
            ui_scale: Some(1.0),
            all_windows: true,
        },
    );
    let drawn = viewport.layout_windows().unwrap().to_vec();
    let registry = match &viewport.scene {
        Scene::Layout(scene) => scene.registry().clone(),
        _ => panic!("no layout subject is shown"),
    };
    let hides = |name: &String| {
        registry
            .get(name)
            .unwrap()
            .styles
            .contains(&WindowStyle::HidesOthers)
    };
    let (first, rest): (Vec<String>, Vec<String>) = drawn.iter().cloned().partition(hides);
    assert_eq!(first, ["world_map"], "{drawn:?}");
    assert_eq!(drawn[..first.len()], first[..], "{drawn:?}");
    // The rest keep the role order.
    let order: Vec<String> = WindowRole::ALL
        .iter()
        .map(|role| role.name().to_owned())
        .filter(|name| rest.contains(name))
        .collect();
    assert_eq!(rest, order);
    assert!(rest.iter().any(|name| name == "minimap"), "{drawn:?}");

    let map = show(
        &mut viewport,
        Subject::LayoutWindow {
            window: "world_map".to_owned(),
            set: None,
            ui_scale: Some(1.0),
        },
    );
    // The world map alone fills the rectangle with its one opaque colour.
    let cover: Vec<_> = map
        .iter()
        .enumerate()
        .filter(|(index, _)| inside(*index))
        .map(|(_, pixel)| *pixel)
        .collect();
    assert!(
        cover.iter().all(|pixel| *pixel == cover[0] && *pixel != HOST),
        "the world map does not cover the rectangle"
    );
    assert_ne!(all, map, "the world map hid the windows drawn after it");
}

// ENG-160: a front-end screen draws the windows of the front-end set it shows, as the layout subject draws them,
// without a server; an unknown screen, or one whose windows the registry lacks, fails as Missing.
#[test]
fn eng_160_a_front_end_screen_draws_its_windows() {
    let (_store, release) = layout_release();
    let mut viewport = viewport_for(release);
    viewport.set_resolution(UI_RESOLUTION);
    let screen = show(
        &mut viewport,
        Subject::FrontScreen {
            screen: "login".to_owned(),
            set: None,
            ui_scale: Some(1.0),
        },
    );
    assert_drawn(&screen, "front-end screen");
    let window = show(
        &mut viewport,
        Subject::LayoutWindow {
            window: "login".to_owned(),
            set: None,
            ui_scale: Some(1.0),
        },
    );
    assert_eq!(screen, window, "the screen is not drawn as its window is");

    for screen in ["no_such_screen", "splash"] {
        viewport.set_subject(Subject::FrontScreen {
            screen: screen.to_owned(),
            set: None,
            ui_scale: None,
        });
        load(&mut viewport).unwrap_err();
        assert!(
            matches!(viewport.state(), ViewportState::Failed(ViewportError::Missing(_))),
            "{screen}: {:?}",
            viewport.state()
        );
    }
}

// ENG-160: a missing asset or zone ID and a broken asset leave the viewport Failed with the reason, without a
// panic; it still draws (nothing of the subject) and takes the next subject.
#[test]
fn eng_160_a_missing_id_and_a_broken_asset_fail_as_values() {
    let folder = folder(base);
    let opened = open_folder(folder.path(), Limits::default()).unwrap();
    let mesh = opened
        .resolver
        .assets_for(Role::Both)
        .map(|asset| asset.entry().clone())
        .find(|entry| entry.kind == AssetKind::Mesh && entry.id.as_str().starts_with("meshes/"))
        .unwrap();
    let broken = b"not a mesh".to_vec();
    let entry = AssetEntry {
        size: broken.len() as u64,
        stored_size: broken.len() as u64,
        hash: BlobHash::digest(&broken),
        ..mesh.clone()
    };
    let resolver = opened
        .resolver
        .with_asset(entry, broken, &crate::package::supported_formats())
        .unwrap()
        .unwrap();
    let mut viewport = viewport_for(OpenedPackage {
        origin: opened.origin,
        resolver: Arc::new(resolver),
    });

    for (subject, missing) in [
        (Subject::Model("meshes/no_such_mesh.glb".parse().unwrap()), true),
        (
            Subject::Effect("fx/no_such_effect.cseffect".parse().unwrap()),
            true,
        ),
        (
            Subject::Character(Look::new("characters/no_such.cschr".parse().unwrap())),
            true,
        ),
        (
            Subject::Zone {
                id: 65_535,
                view: ZoneView::Default,
            },
            true,
        ),
        (Subject::Model(mesh.id.clone()), false),
        (Subject::Effect(mesh.id.clone()), false),
    ] {
        viewport.set_subject(subject.clone());
        let error = load(&mut viewport).unwrap_err();
        assert_eq!(
            viewport.state(),
            &ViewportState::Failed(error.clone()),
            "{subject:?}"
        );
        assert_eq!(
            matches!(error, ViewportError::Missing(_)),
            missing,
            "{subject:?}: {error}"
        );
        assert!(viewport.object().is_none() && viewport.world().is_none());
        viewport.update(STEP).unwrap();
        draw(&mut viewport);
    }
    let pixels = show(
        &mut viewport,
        Subject::Model("characters/hero/hero.cschr".parse().unwrap()),
    );
    assert_drawn(&pixels, "a model after failures");
}

// ENG-160: a subject set while another waits to load replaces it, and the replaced one is never loaded; a subject
// set while one is shown keeps that one drawn until the new one has loaded.
#[test]
fn eng_160_a_subject_changed_mid_load_replaces_the_waiting_one() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    viewport.set_subject(Subject::Model("meshes/no_such_mesh.glb".parse().unwrap()));
    viewport.set_subject(Subject::Model(mesh.clone()));
    assert_eq!(viewport.state(), &ViewportState::Loading);
    load(&mut viewport).unwrap();
    assert_eq!(
        viewport.state(),
        &ViewportState::Ready,
        "the replaced subject was loaded"
    );
    assert_eq!(viewport.subject(), Some(&Subject::Model(mesh.clone())));
    let shown = draw(&mut viewport);

    viewport.set_subject(Subject::Zone {
        id: 1,
        view: ZoneView::Default,
    });
    viewport.set_subject(Subject::Model("meshes/no_such_mesh.glb".parse().unwrap()));
    assert_eq!(viewport.state(), &ViewportState::Loading);
    assert_eq!(
        draw(&mut viewport),
        shown,
        "the shown model was dropped before the next update"
    );
    load(&mut viewport).unwrap_err();
    assert!(viewport.world().is_none(), "the replaced zone was loaded");
    assert!(matches!(
        viewport.state(),
        ViewportState::Failed(ViewportError::Missing(_))
    ));
}

/// A load hook that holds each background load back until the test releases it, and reports each subject it holds
/// with the name of the thread it runs on.
struct Gate {
    started: mpsc::Receiver<(Subject, Option<String>)>,
    release: mpsc::Sender<()>,
}

impl Gate {
    fn on(viewport: &mut Viewport) -> Self {
        let (report, started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        viewport.set_load_hook(Some(Arc::new(move |subject: &Subject| {
            let thread = std::thread::current().name().map(str::to_owned);
            let _ = report.send((subject.clone(), thread));
            // A test that ended drops the sender, which lets the load go on.
            let _ = released.lock().unwrap().recv_timeout(WAIT);
        })));
        Self { started, release }
    }

    /// The next subject held, and the thread holding it.
    fn started(&self) -> (Subject, Option<String>) {
        self.started
            .recv_timeout(Duration::from_secs(10))
            .expect("no load reached the loader thread")
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }
}

/// Two meshes of different extents, with the bounds each loads with.
fn two_meshes(viewport: &mut Viewport) -> [(AssetId, Aabb); 2] {
    let ids: Vec<AssetId> = viewport
        .resolver()
        .assets_for(Role::Both)
        .map(|asset| asset.entry())
        .filter(|entry| entry.kind == AssetKind::Mesh && entry.id.as_str().ends_with(".glb"))
        .map(|entry| entry.id.clone())
        .collect();
    let mut sized: Vec<(AssetId, Aabb)> = Vec::new();
    for id in ids {
        viewport.set_subject(Subject::Model(id.clone()));
        load(viewport).unwrap();
        let bounds = viewport.bounds().unwrap();
        if let Some(first) = sized.first()
            && (first.1.min, first.1.max) != (bounds.min, bounds.max)
        {
            return [first.clone(), (id, bounds)];
        }
        sized.push((id, bounds));
    }
    panic!("the package has no two meshes of different extents");
}

// ENG-160: a model loads on the viewport's loader thread, not the host's: while the load is held back, updates
// return, the state stays Loading and the subject shown before stays shown and drawn; once the load goes on the
// subject is Ready and drawn.
#[test]
fn eng_160_update_returns_while_a_slow_load_runs_and_the_subject_is_ready_after() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let [(first, _), (second, second_bounds)] = two_meshes(&mut viewport);
    let before = show(&mut viewport, Subject::Model(first.clone()));

    let gate = Gate::on(&mut viewport);
    viewport.set_subject(Subject::Model(second.clone()));
    viewport.update(STEP).unwrap();
    let (held, thread) = gate.started();
    assert_eq!(held, Subject::Model(second.clone()));
    assert_eq!(
        thread.as_deref(),
        Some(LOADER_THREAD),
        "the load ran on the host's thread"
    );
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
        assert_eq!(viewport.state(), &ViewportState::Loading);
    }
    assert_eq!(viewport.shown, Some(Subject::Model(first)));
    assert_eq!(
        draw(&mut viewport),
        before,
        "the subject shown before was not drawn while the next one loaded"
    );

    gate.release();
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Ready);
    assert_eq!(viewport.shown, Some(Subject::Model(second)));
    let bounds = viewport.bounds().unwrap();
    assert_eq!((bounds.min, bounds.max), (second_bounds.min, second_bounds.max));
    viewport.update(STEP).unwrap();
    assert_drawn(&draw(&mut viewport), "a model loaded in the background");
}

// ENG-160: subjects set while a model loads in the background replace it: the running load's result is discarded, a
// subject replaced while it waited behind that load is never loaded, and the newest subject is the one shown.
#[test]
fn eng_160_a_subject_replaced_mid_load_ends_on_the_newest() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let [(first, _), (second, second_bounds)] = two_meshes(&mut viewport);
    viewport.clear();
    let gate = Gate::on(&mut viewport);

    viewport.set_subject(Subject::Model(first.clone()));
    viewport.update(STEP).unwrap();
    assert_eq!(gate.started().0, Subject::Model(first));
    let waiting = Subject::Model("meshes/no_such_mesh.glb".parse().unwrap());
    viewport.set_subject(waiting.clone());
    viewport.update(STEP).unwrap();
    viewport.set_subject(Subject::Model(second.clone()));
    viewport.update(STEP).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Loading);

    gate.release();
    let (next, _) = gate.started();
    assert_eq!(
        next,
        Subject::Model(second.clone()),
        "the replaced waiting subject was loaded"
    );
    gate.release();
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Ready);
    assert_eq!(viewport.subject(), Some(&Subject::Model(second.clone())));
    assert_eq!(viewport.shown, Some(Subject::Model(second)));
    let bounds = viewport.bounds().unwrap();
    assert_eq!(
        (bounds.min, bounds.max),
        (second_bounds.min, second_bounds.max),
        "a replaced load's scene is shown"
    );
}

// ENG-160: a model that fails to load in the background, and a load that panics on the loader thread, leave the
// viewport Failed with the reason as a value; the next subject still loads.
#[test]
fn eng_160_a_background_load_that_fails_or_panics_is_failed() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");

    // A load may finish, and fail, within the update that starts it; `load` takes either.
    viewport.set_subject(Subject::Model("meshes/no_such_mesh.glb".parse().unwrap()));
    let error = load(&mut viewport).unwrap_err();
    assert!(matches!(error, ViewportError::Missing(_)), "{error:?}");
    assert_eq!(viewport.state(), &ViewportState::Failed(error));

    viewport.set_load_hook(Some(Arc::new(|_: &Subject| panic!("a synthetic loader fault"))));
    viewport.set_subject(Subject::Model(mesh.clone()));
    let error = load(&mut viewport).unwrap_err();
    let ViewportError::Load(reason) = &error else {
        panic!("a panicking load failed with {error:?}");
    };
    assert!(reason.contains("a synthetic loader fault"), "{reason}");
    assert_eq!(viewport.state(), &ViewportState::Failed(error.clone()));
    assert!(viewport.object().is_none());

    viewport.set_load_hook(None);
    let pixels = show(&mut viewport, Subject::Model(mesh));
    assert_drawn(&pixels, "a model after a failed background load");
}

/// Sets `subject` with its load held back on the loader thread: updates return and the state stays Loading; once
/// released the subject is Ready.
fn held_then_ready(viewport: &mut Viewport, subject: Subject) {
    let gate = Gate::on(viewport);
    viewport.set_subject_keep_camera(subject.clone());
    viewport.update(STEP).unwrap();
    let (held, thread) = gate.started();
    assert_eq!(held, subject);
    assert_eq!(
        thread.as_deref(),
        Some(LOADER_THREAD),
        "{subject:?} loaded on the host's thread"
    );
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
        assert_eq!(viewport.state(), &ViewportState::Loading, "{subject:?}");
    }
    assert!(
        matches!(viewport.scene, Scene::None),
        "{subject:?} was shown before its load went on"
    );
    gate.release();
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Ready, "{subject:?}");
    viewport.set_load_hook(None);
}

// ENG-160: a layout window and an effect load on the loader thread as a model does: held back, they stay Loading
// while updates return; once their loads go on they are Ready and drawn.
#[test]
fn eng_160_a_layout_window_and_an_effect_load_in_the_background() {
    let (_store, release) = layout_release();
    let mut viewport = viewport_for(release);
    viewport.set_resolution(UI_RESOLUTION);
    held_then_ready(
        &mut viewport,
        Subject::LayoutWindow {
            window: "login".to_owned(),
            set: None,
            ui_scale: Some(1.0),
        },
    );
    assert_drawn(&draw(&mut viewport), "a layout window loaded in the background");

    let folder = folder(with_effects);
    let mut viewport = self::viewport(folder.path());
    viewport.set_camera(Camera {
        target: Vec3::new(0.0, 1.0, 0.0),
        ..Camera::default()
    });
    let empty = draw(&mut viewport);
    held_then_ready(
        &mut viewport,
        Subject::Effect("fx/boards.cseffect".parse().unwrap()),
    );
    let drawn = (0..20).any(|_| {
        viewport.update(STEP).unwrap();
        draw(&mut viewport) != empty
    });
    assert!(drawn, "the effect loaded in the background was never drawn");
}

// ENG-161: the host rewrites an asset of a folder package and names it; the viewport reloads it as hot reload does,
// keeping the camera, on its preparation thread (Q-1831): `reload` returns and a later update applies it. Naming an
// unchanged asset reloads nothing, and a rewrite that no longer loads keeps the old package and subject, the error
// returned by the update that finds it.
#[test]
fn eng_161_reload_picks_up_a_rewritten_asset_in_a_folder_package() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let resolver = Arc::clone(viewport.resolver());
    let meshes: Vec<_> = resolver
        .assets_for(Role::Both)
        .map(|asset| asset.entry().clone())
        .filter(|entry| entry.kind == AssetKind::Mesh && entry.id.as_str().starts_with("meshes/"))
        .collect();
    // Two meshes of different extents, so the subject's bounds show which one is loaded.
    let mut sized = Vec::new();
    for mesh in meshes.iter().filter(|mesh| mesh.id.as_str().ends_with(".glb")) {
        viewport.set_subject(Subject::Model(mesh.id.clone()));
        load(&mut viewport).unwrap();
        let bounds = viewport.bounds().unwrap();
        sized.push((mesh, (bounds.min, bounds.max)));
    }
    let (target, other) = sized
        .iter()
        .flat_map(|a| sized.iter().map(move |b| (a, b)))
        .find(|(a, b)| a.1 != b.1)
        .map(|(a, b)| (a.0, b.0))
        .unwrap();
    show(&mut viewport, Subject::Model(target.id.clone()));
    let before = viewport.bounds().unwrap();
    viewport.orbit(0.3, 0.1);
    let camera = viewport.camera().clone();

    viewport.reload(std::slice::from_ref(&target.id)).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(
        Arc::ptr_eq(viewport.resolver(), &resolver),
        "an unchanged asset reloaded the package"
    );

    let path = folder.path().join(target.id.as_str());
    std::fs::copy(folder.path().join(other.id.as_str()), &path).unwrap();
    viewport.reload(std::slice::from_ref(&target.id)).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Loading);
    viewport.wait_prepared(WAIT).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert_eq!(
        viewport
            .resolver()
            .get(&target.id)
            .map(|asset| asset.entry().hash),
        Some(other.hash),
        "the reloaded package does not hold the rewritten asset"
    );
    let after = viewport.bounds().unwrap();
    assert_ne!(
        (before.min, before.max),
        (after.min, after.max),
        "the subject was not loaded again"
    );
    assert_eq!(viewport.camera(), &camera, "the reload moved the camera");
    assert_drawn(&draw(&mut viewport), "the reloaded model");

    let reloaded = Arc::clone(viewport.resolver());
    std::fs::write(&path, b"not a mesh").unwrap();
    viewport.reload(std::slice::from_ref(&target.id)).unwrap();
    let error = viewport.wait_prepared(WAIT).unwrap_err();
    assert!(matches!(error, ViewportError::Reload(_)), "{error:?}");
    assert!(
        Arc::ptr_eq(viewport.resolver(), &reloaded),
        "a broken rewrite replaced the package"
    );
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(viewport.object().is_some());
}

/// A preparation hook that holds the package's preparation back until the test releases it, and reports the thread
/// it runs on.
struct PrepareGate {
    started: mpsc::Receiver<Option<String>>,
    release: mpsc::Sender<()>,
}

impl PrepareGate {
    fn new() -> (Self, PrepareHook) {
        let (report, started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let hook: PrepareHook = Arc::new(move || {
            let _ = report.send(std::thread::current().name().map(str::to_owned));
            // A test that ended drops the sender, which lets the preparation go on.
            let _ = released.lock().unwrap().recv_timeout(WAIT);
        });
        (Self { started, release }, hook)
    }

    /// The thread the held preparation runs on.
    fn started(&self) -> Option<String> {
        self.started
            .recv_timeout(Duration::from_secs(10))
            .expect("no preparation started")
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }
}

/// Every pixel inside the rectangle is one colour, and the host's outside it are kept.
fn assert_placeholder(pixels: &[[u8; 4]]) {
    let (rect, outside): (Vec<_>, Vec<_>) = pixels.iter().enumerate().partition(|(index, _)| inside(*index));
    assert!(outside.iter().all(|(_, pixel)| **pixel == HOST));
    assert!(
        rect.iter()
            .all(|(_, pixel)| **pixel == *rect[0].1 && **pixel != HOST),
        "the placeholder is not one colour over the rectangle"
    );
}

// ENG-160 (Q-1831): creating a viewport reads nothing on the caller's thread. With the package's preparation held
// back, `Viewport::new` has returned, the preparation runs on the viewport's own thread, nothing of the package is
// there yet (no caches, no zones), the state is Loading and the viewport draws a flat placeholder; a subject set
// meanwhile waits while updates return. Once the preparation goes on, the subject loads and is Ready and drawn.
#[test]
fn eng_160_creating_a_viewport_returns_while_its_package_is_prepared_off_the_thread() {
    let folder = folder(base);
    let package = open_folder(folder.path(), Limits::default()).unwrap();
    let gpu = GpuDevice::headless().unwrap();
    let (gate, hook) = PrepareGate::new();
    let mut viewport = Viewport::with_prepare_hook(&gpu, config_for(package), hook).unwrap();
    assert_eq!(
        gate.started().as_deref(),
        Some(PREPARE_THREAD),
        "the package was prepared on the caller's thread"
    );
    assert_eq!(viewport.state(), &ViewportState::Loading);
    assert!(viewport.is_preparing());
    assert!(viewport.assets().is_none() && viewport.parts().is_none());
    assert!(viewport.zones().is_none() && viewport.zones_error().is_none());

    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    viewport.set_subject(Subject::Model(mesh.clone()));
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
        assert_eq!(viewport.state(), &ViewportState::Loading);
    }
    assert!(viewport.object().is_none());
    assert_placeholder(&draw(&mut viewport));
    assert_eq!(viewport.state(), &ViewportState::Loading);

    gate.release();
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Ready);
    assert!(!viewport.is_preparing());
    assert!(viewport.assets().is_some());
    assert!(viewport.zones().is_some(), "{:?}", viewport.zones_error());
    assert_eq!(viewport.subject(), Some(&Subject::Model(mesh)));
    viewport.update(STEP).unwrap();
    assert_drawn(&draw(&mut viewport), "a model set while the package was prepared");
}

// ENG-160 (Q-1831): changing the package reads nothing on the caller's thread. With the new package's preparation
// held back, `replace_package` has returned, the state is Loading and the subject and package shown before stay
// drawn and held; once the preparation goes on, an update applies the new package and the subject loaded again from
// it, with the camera kept.
#[test]
fn eng_160_changing_the_package_returns_while_it_is_prepared_and_keeps_the_subject_drawn() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    let before = show(&mut viewport, Subject::Model(mesh.clone()));
    viewport.orbit(0.3, 0.1);
    viewport.update(STEP).unwrap();
    let before_resolver = Arc::clone(viewport.resolver());
    let camera = viewport.camera().clone();

    let reopened = open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&reopened.resolver, &[]).unwrap();
    let (gate, hook) = PrepareGate::new();
    viewport.set_prepare_hook(Some(hook));
    viewport
        .replace_package(Arc::clone(&reopened.resolver), profile)
        .unwrap();
    assert_eq!(
        gate.started().as_deref(),
        Some(PREPARE_THREAD),
        "the package was prepared on the caller's thread"
    );
    for _ in 0..3 {
        viewport.update(STEP).unwrap();
        assert_eq!(viewport.state(), &ViewportState::Loading);
    }
    assert!(Arc::ptr_eq(viewport.resolver(), &before_resolver));
    assert!(
        viewport.object().is_some(),
        "the subject shown before was dropped"
    );
    let held = draw(&mut viewport);
    assert_drawn(&held, "the subject shown while the package is prepared");

    gate.release();
    viewport.wait_prepared(WAIT).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(Arc::ptr_eq(viewport.resolver(), &reopened.resolver));
    assert!(Arc::ptr_eq(
        &viewport.assets().unwrap().resolver,
        &reopened.resolver
    ));
    assert_eq!(viewport.subject(), Some(&Subject::Model(mesh)));
    assert!(viewport.object().is_some(), "the subject was not loaded again");
    assert_eq!(viewport.camera(), &camera, "the package change moved the camera");
    viewport.update(STEP).unwrap();
    assert_eq!(draw(&mut viewport), held);
    assert_ne!(held, before, "the orbit did not change the picture");
}

// ENG-160 (Q-1831): a zones table the host already read is used as given, not read from the package: it is the
// table the viewport holds (the same allocation) and its zones load, and a package without a zones table holds it
// too, where reading would have found none.
#[test]
fn eng_160_a_host_supplied_zones_table_is_used_without_reading() {
    let folder = folder(base);
    let package = open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&package.resolver, &[]).unwrap();
    let zones = Arc::new(zones_for_release(&package.resolver, &profile).unwrap().unwrap());
    let gpu = GpuDevice::headless().unwrap();

    let mut config = config_for(package);
    config.zones = Some(Arc::clone(&zones));
    let mut viewport = Viewport::new(&gpu, config).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    assert!(
        viewport.zones().is_some_and(|held| std::ptr::eq(held, &*zones)),
        "the viewport read its own zones table"
    );
    assert_eq!(viewport.zones_error(), None);
    let pixels = show(
        &mut viewport,
        Subject::Zone {
            id: 1,
            view: ZoneView::Default,
        },
    );
    assert_drawn(&pixels, "a zone of the host's table");

    let (_store, release) = layout_release();
    let without = viewport_for(release.clone());
    assert!(without.zones().is_none(), "the layout package has a zones table");
    let mut config = config_for(release);
    config.zones = Some(Arc::clone(&zones));
    let mut viewport = Viewport::new(&gpu, config).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    assert!(viewport.zones().is_some_and(|held| std::ptr::eq(held, &*zones)));
}

// ENG-160 (Q-1831): a package that fails to prepare (a profile that does not load) or a preparation that panics
// leaves the viewport Failed with the reason as a value; the update that finds it returns it, a subject set after
// fails with it rather than waiting, and the viewport still draws its placeholder.
#[test]
fn eng_160_a_package_that_fails_to_prepare_is_failed_not_a_panic() {
    let folder = folder(base);
    let gpu = GpuDevice::headless().unwrap();
    let package = || open_folder(folder.path(), Limits::default()).unwrap();
    let mesh = Subject::Model(
        package()
            .resolver
            .assets_for(Role::Both)
            .map(|asset| asset.entry())
            .find(|entry| entry.kind == AssetKind::Mesh)
            .map(|entry| entry.id.clone())
            .unwrap(),
    );

    let mut config = config_for(package());
    config.profile_overrides = vec!["not an override".to_owned()];
    let mut viewport = Viewport::new(&gpu, config).unwrap();
    assert_eq!(viewport.state(), &ViewportState::Loading);
    let error = viewport.wait_prepared(WAIT).unwrap_err();
    assert_eq!(viewport.state(), &ViewportState::Failed(error.clone()));
    assert!(viewport.assets().is_none());
    viewport.set_subject(mesh.clone());
    assert_eq!(viewport.update(STEP), Err(error.clone()));
    assert_eq!(viewport.state(), &ViewportState::Failed(error));
    assert_placeholder(&draw(&mut viewport));

    let hook: PrepareHook = Arc::new(|| panic!("a synthetic preparation fault"));
    let mut viewport = Viewport::with_prepare_hook(&gpu, config_for(package()), hook).unwrap();
    viewport.set_subject(mesh);
    let error = loop {
        match viewport.update(STEP) {
            Err(error) => break error,
            Ok(()) => {
                assert_eq!(viewport.state(), &ViewportState::Loading);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let ViewportError::Load(reason) = &error else {
        panic!("a panicking preparation failed with {error:?}");
    };
    assert!(reason.contains("a synthetic preparation fault"), "{reason}");
    assert_eq!(viewport.state(), &ViewportState::Failed(error.clone()));
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Failed(error));
    assert_placeholder(&draw(&mut viewport));
}

/// A step hook that holds each step the preparation and loader threads report, while armed, until the test releases
/// it, and hands the test each step it holds.
struct StepGate {
    steps: mpsc::Receiver<LoadStep>,
    release: mpsc::Sender<()>,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl StepGate {
    fn new() -> (Self, StepHook) {
        let (report, steps) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let held = Arc::clone(&armed);
        let hook: StepHook = Arc::new(move |step: &LoadStep| {
            if !held.load(Ordering::Acquire) {
                return;
            }
            let _ = report.send(step.clone());
            // A test that ended drops the sender, which lets the thread go on.
            let _ = released.lock().unwrap().recv_timeout(WAIT);
        });
        (
            Self {
                steps,
                release,
                armed,
            },
            hook,
        )
    }

    /// The next step held, if one is within `timeout`.
    fn next(&self, timeout: Duration) -> Option<LoadStep> {
        self.steps.recv_timeout(timeout).ok()
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }

    /// Lets every step through from now on, and the one held, if any.
    fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
        while self.steps.try_recv().is_ok() {}
        let _ = self.release.send(());
    }
}

// ENG-160 (Q-1855): while it loads, the viewport says what it waits on. With the package's preparation held back it
// waits on preparing the package, also for a subject set meanwhile; then on the runtime profile and the renderer;
// then, with the look's load held, on the look's character by its ID, on the part it wears as that loads, and on the
// textures with the count still pending. Each step held on its thread is the step `waiting_on` reports, and nothing
// once Ready. A load replaced while it is held never shows its step: the newer subject's shows.
#[test]
fn eng_160_waiting_on_names_each_step_of_a_slow_load() {
    let folder = folder(base);
    let package = open_folder(folder.path(), Limits::default()).unwrap();
    let gpu = GpuDevice::headless().unwrap();
    let (prepare_gate, prepare_hook) = PrepareGate::new();
    let (steps, step_hook) = StepGate::new();
    let mut viewport = Viewport::with_hooks(&gpu, config_for(package), prepare_hook, step_hook).unwrap();
    prepare_gate.started();
    assert_eq!(viewport.waiting_on(), Some(LoadStep::Preparing));

    let hero: AssetId = "characters/hero/hero.cschr".parse().unwrap();
    let head: AssetId = "characters/hero/head.part.glb".parse().unwrap();
    let mut look = Look::new(hero.clone());
    look.parts = vec![("head".to_owned(), Some(head.clone()))];
    viewport.set_subject(Subject::Character(look));
    viewport.update(STEP).unwrap();
    assert_eq!(
        viewport.waiting_on(),
        Some(LoadStep::Preparing),
        "a subject waiting for the package did not report the package's step"
    );

    let gate = Gate::on(&mut viewport);
    prepare_gate.release();
    let mut seen = Vec::new();
    let mut held_load = false;
    let deadline = std::time::Instant::now() + WAIT;
    while viewport.state() != &ViewportState::Ready {
        if let Ok((subject, _)) = gate.started.try_recv() {
            assert!(matches!(subject, Subject::Character(_)));
            assert_eq!(
                viewport.waiting_on(),
                Some(LoadStep::Subject { asset: hero.clone() }),
                "a look held before its load did not report its character"
            );
            held_load = true;
            gate.release();
        } else if let Some(step) = steps.next(Duration::from_millis(20)) {
            assert_eq!(
                viewport.waiting_on().as_ref(),
                Some(&step),
                "the step held on its thread is not the step reported"
            );
            seen.push(step);
            steps.release();
        } else {
            assert!(
                std::time::Instant::now() < deadline,
                "the load never ended: {:?}",
                viewport.state()
            );
            viewport.update(STEP).unwrap();
        }
    }
    assert!(held_load, "the look's load was never held");
    assert_eq!(viewport.waiting_on(), None, "a Ready viewport waits on something");
    let first = |wanted: &dyn Fn(&LoadStep) -> bool| {
        seen.iter()
            .position(wanted)
            .unwrap_or_else(|| panic!("a step was never reported: {seen:?}"))
    };
    let profile = first(&|step| *step == LoadStep::Profile);
    let renderer = first(&|step| *step == LoadStep::Renderer);
    let character = first(&|step| matches!(step, LoadStep::Subject { asset } if *asset == hero));
    let part = first(&|step| matches!(step, LoadStep::Subject { asset } if *asset == head));
    let textures = first(&|step| matches!(step, LoadStep::Textures { pending } if *pending > 0));
    assert!(
        profile < renderer && renderer < character && character < part && character < textures,
        "the steps came out of order: {seen:?}"
    );

    // A load replaced while it is held: its step goes with it, and the newer subject's shows.
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    viewport.set_load_hook(None);
    viewport.set_subject(Subject::Model(mesh.clone()));
    viewport.update(STEP).unwrap();
    let held = steps.next(WAIT).expect("the model's load reported no step");
    assert_eq!(held, LoadStep::Subject { asset: mesh.clone() });
    assert_eq!(viewport.waiting_on().as_ref(), Some(&held));
    let hero_again = Subject::Character(Look::new(hero.clone()));
    viewport.set_subject(hero_again.clone());
    let newer = Some(LoadStep::Subject { asset: hero.clone() });
    assert_eq!(viewport.waiting_on(), newer, "a replaced load's step shows");
    viewport.update(STEP).unwrap();
    assert_eq!(viewport.waiting_on(), newer, "a replaced load's step shows");
    steps.disarm();
    assert_eq!(viewport.wait_ready(WAIT), &ViewportState::Ready);
    assert_eq!(viewport.subject(), Some(&hero_again));
    assert_eq!(viewport.waiting_on(), None);
}

/// Waits until the hook `hook` is held by the viewport alone: the job or preparation that held a copy has ended.
fn ended<T: ?Sized>(hook: &Arc<T>) {
    let deadline = std::time::Instant::now() + WAIT;
    while Arc::strong_count(hook) > 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the held thread never ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Lets updates run for a while, as a host's frames would, so a late result would be applied.
fn frames(viewport: &mut Viewport) {
    for _ in 0..20 {
        viewport.update(STEP).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ENG-160 (Q-1855): the host cancels a running load. With subject A shown and B's load held on the loader thread,
// `cancel_load` returns at once to A: Ready, `subject()` names A, nothing is waited on and A is still drawn. B's load,
// released, never replaces A. A cancel with nothing loading changes nothing.
#[test]
fn eng_160_cancel_load_mid_load_returns_to_the_subject_ready_before() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let [(first, first_bounds), (second, _)] = two_meshes(&mut viewport);
    let before = show(&mut viewport, Subject::Model(first.clone()));

    let gate = Gate::on(&mut viewport);
    viewport.set_subject(Subject::Model(second.clone()));
    viewport.update(STEP).unwrap();
    assert_eq!(gate.started().0, Subject::Model(second));
    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert_eq!(viewport.subject(), Some(&Subject::Model(first.clone())));
    assert_eq!(viewport.waiting_on(), None);
    assert_eq!(
        draw(&mut viewport),
        before,
        "the subject ready before is not drawn after the cancel"
    );

    gate.release();
    ended(viewport.load_hook.as_ref().unwrap());
    frames(&mut viewport);
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert_eq!(viewport.subject(), Some(&Subject::Model(first.clone())));
    assert_eq!(viewport.shown, Some(Subject::Model(first.clone())));
    let bounds = viewport.bounds().unwrap();
    assert_eq!(
        (bounds.min, bounds.max),
        (first_bounds.min, first_bounds.max),
        "the cancelled load's result replaced the subject"
    );

    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert_eq!(viewport.subject(), Some(&Subject::Model(first)));
    assert_drawn(
        &draw(&mut viewport),
        "the subject after a cancel with nothing loading",
    );
}

// ENG-160 (Q-1855): a cancel with no subject ready ends Empty with no subject: a load held on the loader thread, a
// subject waiting for its load, and the first preparation of the package. After that last one there is no package:
// a subject set fails saying the preparation was cancelled, and a package given again prepares and loads.
#[test]
fn eng_160_cancel_load_with_nothing_ready_ends_empty() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let mesh = first_of(&viewport, AssetKind::Mesh, "meshes/");
    let gate = Gate::on(&mut viewport);
    viewport.set_subject(Subject::Model(mesh.clone()));
    viewport.update(STEP).unwrap();
    assert_eq!(gate.started().0, Subject::Model(mesh.clone()));
    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Empty);
    assert_eq!(viewport.subject(), None);
    assert_eq!(viewport.waiting_on(), None);
    gate.release();
    ended(viewport.load_hook.as_ref().unwrap());
    frames(&mut viewport);
    assert_eq!(viewport.state(), &ViewportState::Empty);
    assert!(viewport.object().is_none(), "the cancelled load was shown");

    viewport.set_load_hook(None);
    viewport.set_subject(Subject::Model(mesh.clone()));
    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Empty);
    frames(&mut viewport);
    assert!(
        viewport.object().is_none(),
        "the cancelled waiting subject was loaded"
    );

    let package = || open_folder(folder.path(), Limits::default()).unwrap();
    let gpu = GpuDevice::headless().unwrap();
    let (prepare_gate, hook) = PrepareGate::new();
    let mut viewport = Viewport::with_prepare_hook(&gpu, config_for(package()), hook).unwrap();
    prepare_gate.started();
    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Empty);
    assert!(!viewport.is_preparing());
    assert_eq!(viewport.waiting_on(), None);
    prepare_gate.release();
    ended(viewport.prepare_hook.as_ref().unwrap());
    frames(&mut viewport);
    assert_eq!(viewport.state(), &ViewportState::Empty);
    assert!(
        viewport.assets().is_none(),
        "the cancelled preparation was applied"
    );
    viewport.set_subject(Subject::Model(mesh.clone()));
    let error = viewport.update(STEP).unwrap_err();
    assert!(
        matches!(&error, ViewportError::Load(reason) if reason.contains("cancelled")),
        "{error:?}"
    );
    assert_eq!(viewport.state(), &ViewportState::Failed(error));

    viewport.set_prepare_hook(None);
    let reopened = package();
    let profile = RuntimeProfile::load(&reopened.resolver, &[]).unwrap();
    viewport.replace_package(reopened.resolver, profile).unwrap();
    viewport.wait_prepared(WAIT).unwrap();
    assert_drawn(
        &show(&mut viewport, Subject::Model(mesh)),
        "a model after a cancelled first preparation",
    );
}

// ENG-160 (Q-1855): a cancel while a changed package is prepared drops the preparation: the package and subject held
// before stay, Ready and drawn, also when a newer subject waited for the package; the preparation, released, is never
// applied.
#[test]
fn eng_160_cancel_load_during_a_package_change_keeps_the_old_package_and_subject() {
    let folder = folder(base);
    let mut viewport = viewport(folder.path());
    let [(first, _), (second, _)] = two_meshes(&mut viewport);
    let before = show(&mut viewport, Subject::Model(first.clone()));
    let before_resolver = Arc::clone(viewport.resolver());

    let reopened = open_folder(folder.path(), Limits::default()).unwrap();
    let profile = RuntimeProfile::load(&reopened.resolver, &[]).unwrap();
    let (gate, hook) = PrepareGate::new();
    viewport.set_prepare_hook(Some(hook));
    viewport
        .replace_package(Arc::clone(&reopened.resolver), profile)
        .unwrap();
    gate.started();
    viewport.set_subject(Subject::Model(second));
    assert_eq!(viewport.waiting_on(), Some(LoadStep::Preparing));
    viewport.cancel_load();
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(!viewport.is_preparing());
    assert_eq!(viewport.subject(), Some(&Subject::Model(first.clone())));
    assert!(Arc::ptr_eq(viewport.resolver(), &before_resolver));
    assert_eq!(draw(&mut viewport), before);

    gate.release();
    ended(viewport.prepare_hook.as_ref().unwrap());
    frames(&mut viewport);
    assert_eq!(viewport.state(), &ViewportState::Ready);
    assert!(
        Arc::ptr_eq(viewport.resolver(), &before_resolver),
        "the cancelled package change was applied"
    );
    assert!(Arc::ptr_eq(
        &viewport.assets().unwrap().resolver,
        &before_resolver
    ));
    assert_eq!(viewport.subject(), Some(&Subject::Model(first)));
    assert_eq!(draw(&mut viewport), before);
}
