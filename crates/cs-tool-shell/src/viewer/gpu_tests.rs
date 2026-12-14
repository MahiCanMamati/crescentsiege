//! A viewer pane on the shared headless device, showing a synthetic package (ENG-160 in ENG-162).

use cs_pack_core::{AssetId, AssetKind, Limits, Role};
use cs_render::GpuDevice;
use cs_ui::input::{MouseButtonState, UiInput};
use cs_viewer::package::{OpenedPackage, open_folder};
use tempfile::TempDir;

use super::*;
use crate::{
    ViewportId,
    widgets::testing::{Harness, held_at, move_to, press_at, release_at, wheel_at},
};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// The longest the test waits for a subject's background load.
const WAIT: Duration = Duration::from_secs(60);
/// 64 pixels wide, so a texture row is exactly the copy alignment.
const PANE: Rect = Rect {
    x: 100.0,
    y: 50.0,
    w: 64.0,
    h: 48.0,
};

fn synthetic_package() -> (TempDir, OpenedPackage) {
    let folder = tempfile::tempdir().unwrap();
    cs_testdata::generate(folder.path()).unwrap();
    let package = open_folder(folder.path(), Limits::default()).unwrap();
    (folder, package)
}

fn first_mesh(package: &OpenedPackage) -> AssetId {
    package
        .resolver
        .assets_for(Role::Both)
        .map(|asset| asset.entry())
        .find(|entry| entry.kind == AssetKind::Mesh && entry.id.as_str().starts_with("meshes/"))
        .map(|entry| entry.id.clone())
        .unwrap()
}

/// A pane whose viewport is made on the first frame; the configured format is not the texture's.
fn pane(package: OpenedPackage) -> ViewerPane {
    ViewerPane::new(ViewportConfig::new(package, wgpu::TextureFormat::Bgra8UnormSrgb).unwrap())
}

/// Runs one shell frame showing pane `id` with `input`, renders the shown panes and reads the pane's texture.
fn frame(harness: &mut Harness, gpu: &GpuDevice, id: ViewportId, input: UiInput) -> Vec<[u8; 4]> {
    harness.frame(input, |ui| ui.viewport(id, PANE));
    harness.context.viewports().render(gpu, FORMAT);
    let view = harness.context.viewports().texture_view(&id.texture()).unwrap();
    read_back(gpu, view.texture())
}

fn read_back(gpu: &GpuDevice, texture: &wgpu::Texture) -> Vec<[u8; 4]> {
    let device = gpu.device();
    let [width, height] = [texture.width(), texture.height()];
    assert_eq!([width, height], [PANE.w as u32, PANE.h as u32]);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("viewer pane readback"),
        size: u64::from(width * 4 * height),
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
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    let (sender, mapped) = std::sync::mpsc::channel();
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

fn viewer(harness: &mut Harness, id: ViewportId) -> &mut ViewerPane {
    harness.context.viewports().get_mut::<ViewerPane>(id).unwrap()
}

fn middle(press: bool, release: bool, [x, y]: [f64; 2]) -> UiInput {
    UiInput {
        middle: MouseButtonState {
            press,
            held: !release,
            release,
            ..MouseButtonState::default()
        },
        ..move_to(x, y)
    }
}

// ENG-162 with ENG-160: a viewer pane creates its viewport on the shell's device for the pane texture's format on its
// first frame, starts loading the subject the host set before then and, once it has loaded, draws it into the pane's
// texture at the pane's size; a pane with no subject draws something else. A left drag over the pane orbits the camera, a middle drag pans it and
// the wheel zooms it, each changing the picture.
#[test]
fn eng_162_viewer_pane_draws_a_subject_into_its_texture_and_input_moves_the_camera() {
    let gpu = GpuDevice::headless().unwrap();
    let mut harness = Harness::new();
    let (_folder, package) = synthetic_package();
    let mesh = first_mesh(&package);
    let mut model = pane(package);
    model.set_subject(Subject::Model(mesh));
    assert!(model.viewport().is_none());
    let id = harness.context.viewports().add(Box::new(model));
    let (_empty_folder, package) = synthetic_package();
    let empty = harness.context.viewports().add(Box::new(pane(package)));

    frame(&mut harness, &gpu, id, move_to(110.0, 60.0));
    let ready = viewer(&mut harness, id)
        .viewport_mut()
        .unwrap()
        .wait_ready(WAIT)
        .clone();
    assert_eq!(ready, ViewportState::Ready);
    let picture = frame(&mut harness, &gpu, id, move_to(110.0, 60.0));
    let pane = viewer(&mut harness, id);
    assert_eq!(pane.error(), None);
    assert_eq!(pane.state(), ViewportState::Ready);
    let viewport = pane.viewport().unwrap();
    assert_eq!(viewport.resolution(), PixelSize::new(64, 48));
    assert!(
        picture.iter().any(|pixel| *pixel != picture[0]),
        "the model's picture is flat"
    );
    // The empty pane's viewport prepares its package off the frame (Loading, a flat placeholder) before it is
    // Empty.
    let placeholder = frame(&mut harness, &gpu, empty, move_to(0.0, 0.0));
    assert_eq!(viewer(&mut harness, empty).state(), ViewportState::Loading);
    assert!(placeholder.iter().all(|pixel| *pixel == placeholder[0]));
    viewer(&mut harness, empty)
        .viewport_mut()
        .unwrap()
        .wait_prepared(WAIT)
        .unwrap();
    let blank = frame(&mut harness, &gpu, empty, move_to(0.0, 0.0));
    assert_eq!(viewer(&mut harness, empty).state(), ViewportState::Empty);
    assert_ne!(blank, picture, "the subject did not reach the pane's texture");

    // A left drag of 50 pixels to the right turns the camera by 50 pixels' worth.
    let camera = viewer(&mut harness, id).viewport().unwrap().camera().clone();
    frame(&mut harness, &gpu, id, press_at(110.0, 60.0));
    let turned = frame(&mut harness, &gpu, id, held_at(160.0, 60.0));
    frame(&mut harness, &gpu, id, release_at(160.0, 60.0));
    let orbited = viewer(&mut harness, id).viewport().unwrap().camera().clone();
    let expected = wrap_yaw(camera.yaw - 50.0 * ORBIT_RADIANS_PER_PIXEL);
    assert!(
        (orbited.yaw - expected).abs() < 1e-5,
        "yaw {} after the drag, expected {expected}",
        orbited.yaw
    );
    assert_eq!(orbited.target, camera.target);
    assert_ne!(turned, picture, "orbiting kept the picture");

    // A middle drag moves the target; the wheel moves the camera closer.
    frame(&mut harness, &gpu, id, middle(true, false, [110.0, 60.0]));
    let panned = frame(&mut harness, &gpu, id, middle(false, false, [130.0, 70.0]));
    frame(&mut harness, &gpu, id, middle(false, true, [130.0, 70.0]));
    let moved = viewer(&mut harness, id).viewport().unwrap().camera().clone();
    assert_ne!(moved.target, orbited.target, "the middle drag did not pan");
    assert_eq!(moved.yaw, orbited.yaw);
    assert_ne!(panned, turned, "panning kept the picture");
    let zoomed = frame(&mut harness, &gpu, id, wheel_at(130.0, 70.0, 2.0));
    let closer = viewer(&mut harness, id).viewport().unwrap().camera().distance;
    assert!(closer < moved.distance, "the wheel did not zoom in: {closer}");
    assert_ne!(zoomed, panned, "zooming kept the picture");
    assert_eq!(viewer(&mut harness, id).error(), None);
}

/// The camera's yaw wraps into `(-PI, PI]`.
fn wrap_yaw(yaw: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let wrapped = (yaw + PI).rem_euclid(TAU) - PI;
    if wrapped <= -PI { wrapped + TAU } else { wrapped }
}
