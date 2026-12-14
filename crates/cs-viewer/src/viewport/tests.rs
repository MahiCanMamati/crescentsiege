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
        let Scene::Effect(scene) = &viewport.scene else {
            panic!("not an effect scene");
        };
        let now = scene.effects.clocks();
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
        },
    );
    assert_drawn(&hud, "HUD set");
    viewport.set_resolution(PixelSize::new(1024, 768));
    let resized = draw(&mut viewport);
    assert_drawn(&resized, "HUD set at another resolution");
    assert_ne!(resized, hud, "the HUD set was not laid out again");
    assert_eq!(viewport.state(), &ViewportState::Ready);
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
