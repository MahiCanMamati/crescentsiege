//! Tests across the shell: the theme, viewports, the picker hook, panes in a frame, the version.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use cs_platform::window::CursorShape;
use cs_ui::{
    draw::{GlyphAtlasUpdate, UiTexture},
    input::{LogicalKey, NamedKey},
};

use crate::{
    API_VERSION, Axis, Button, PaneId, PaneTree, PickButton, PickKind, PickRequest, Picker, PointerButton,
    Rect, SolidColourPane, ViewportInput, ViewportPane, ViewportTarget,
    widgets::testing::{
        Harness, fills, glyphs, held_at, keys, move_to, named, press_at, release_at, wheel_at,
    },
};

#[test]
fn eng_162_neutral_theme_draws_text_and_controls_without_a_package() {
    // The context loads its font from the shell itself; nothing resolves a package asset.
    let mut harness = Harness::new();
    let mut button = Button::new("Open");
    // The pointer is away from the button, which draws its resting colours.
    let (_, list) = harness.frame(move_to(500.0, 500.0), |ui| {
        button.show(ui, Rect::new(0.0, 0.0, 100.0, 22.0))
    });
    let colours = harness.theme().colours;
    assert!(fills(&list).iter().any(|(_, colour)| *colour == colours.control));
    assert_eq!(glyphs(&list, colours.text), 4);
    assert!(
        list.glyph_atlas_updates
            .iter()
            .any(|update| matches!(update, GlyphAtlasUpdate::Upload { .. }))
    );
    assert!(
        list.quads
            .iter()
            .all(|quad| matches!(quad.texture, UiTexture::Solid | UiTexture::GlyphAtlas(_)))
    );
}

/// A pane that shares what it receives with the test.
#[derive(Default)]
struct Record {
    resizes: Vec<(Rect, f32)>,
    events: Vec<ViewportInput>,
}

struct Recorder(Rc<RefCell<Record>>);

impl ViewportPane for Recorder {
    fn resize(&mut self, rect: Rect, scale: f32) {
        self.0.borrow_mut().resizes.push((rect, scale));
    }

    fn input(&mut self, event: &ViewportInput) -> bool {
        self.0.borrow_mut().events.push(event.clone());
        true
    }

    fn render(&mut self, _target: &mut ViewportTarget<'_>) {}
}

#[test]
fn eng_162_viewport_pane_gets_its_size_and_relative_input_and_draws_its_image() {
    let mut harness = Harness::new();
    let record = Rc::new(RefCell::new(Record::default()));
    let id = harness
        .context
        .viewports()
        .add(Box::new(Recorder(record.clone())));
    let rect = Rect::new(100.0, 50.0, 200.0, 150.0);
    let (_, list) = harness.frame(move_to(150.0, 60.0), |ui| ui.viewport(id, rect));
    // The image samples the pane's texture texel for pixel.
    let image = list
        .quads
        .iter()
        .find(|quad| quad.texture == UiTexture::Asset(id.texture()))
        .unwrap();
    assert_eq!(image.rect, [100.0, 50.0, 300.0, 200.0]);
    assert_eq!(image.uv, [0.0, 0.0, 200.0, 150.0]);
    assert_eq!(
        harness.context.viewports().shown().collect::<Vec<_>>(),
        [(id, rect)]
    );
    // A press, a drag outside (still captured), a release, the wheel, then a key while focused
    // with the pointer gone.
    harness.frame(press_at(110.0, 70.0), |ui| ui.viewport(id, rect));
    harness.frame(held_at(400.0, 70.0), |ui| ui.viewport(id, rect));
    harness.frame(release_at(400.0, 70.0), |ui| ui.viewport(id, rect));
    harness.frame(wheel_at(120.0, 60.0, 1.0), |ui| ui.viewport(id, rect));
    let (output, _) = harness.frame_output(keys(vec![named(NamedKey::ArrowUp)]), |ui| ui.viewport(id, rect));
    assert!(output.unhandled_keys.is_empty());
    // Moving the pane resizes it once; a frame that does not show it leaves it unshown.
    let moved = Rect::new(10.0, 10.0, 50.0, 40.0);
    harness.frame(move_to(0.0, 0.0), |ui| ui.viewport(id, moved));
    harness.frame(move_to(0.0, 0.0), |ui| ui.viewport(id, moved));
    harness.frame(move_to(0.0, 0.0), |_| {});
    assert_eq!(harness.context.viewports().shown().count(), 0);
    let record = record.borrow();
    assert_eq!(record.resizes, [(rect, 1.0), (moved, 1.0)]);
    let left = |pressed, position| ViewportInput::Button {
        button: PointerButton::Left,
        pressed,
        position,
    };
    assert_eq!(
        record.events[..8],
        [
            ViewportInput::PointerMoved {
                position: [50.0, 10.0]
            },
            ViewportInput::PointerMoved {
                position: [10.0, 20.0]
            },
            left(true, [10.0, 20.0]),
            ViewportInput::PointerMoved {
                position: [300.0, 20.0]
            },
            left(false, [300.0, 20.0]),
            ViewportInput::PointerMoved {
                position: [20.0, 10.0]
            },
            ViewportInput::Wheel {
                steps: [0.0, 1.0],
                position: [20.0, 10.0],
            },
            ViewportInput::PointerLeft,
        ]
    );
    assert!(
        matches!(&record.events[8], ViewportInput::Key(key) if key.logical == LogicalKey::Named(NamedKey::ArrowUp))
    );
    assert_eq!(record.events.len(), 9);
}

#[test]
fn eng_162_solid_colour_pane_clears_to_its_colour_in_either_texture_format() {
    let pane = SolidColourPane::new(0x80ff_0000);
    let plain = pane.clear_colour(wgpu::TextureFormat::Rgba8Unorm);
    assert_eq!((plain.r, plain.g, plain.b), (1.0, 0.0, 0.0));
    assert!((plain.a - 128.0 / 255.0).abs() < 1e-9);
    let grey = SolidColourPane::new(0xff80_8080);
    let linear = grey.clear_colour(wgpu::TextureFormat::Rgba8UnormSrgb);
    assert!((linear.r - 0.2158).abs() < 1e-3, "{}", linear.r);
}

struct HostPicker {
    asked: Vec<(PickKind, String)>,
}

impl Picker for HostPicker {
    fn pick_folder(&mut self, request: &PickRequest) -> Option<PathBuf> {
        self.asked.push((PickKind::Folder, request.title.clone()));
        Some(PathBuf::from("picked-folder"))
    }

    fn pick_file(&mut self, request: &PickRequest) -> Option<PathBuf> {
        self.asked.push((PickKind::File, request.title.clone()));
        None
    }
}

#[test]
fn eng_162_pick_button_asks_the_host_picker_and_is_disabled_without_one() {
    let mut harness = Harness::new();
    let request = PickRequest {
        title: "Choose a package folder".into(),
        ..PickRequest::default()
    };
    let mut button = PickButton::new("Browse", PickKind::Folder, request);
    let rect = Rect::new(0.0, 0.0, 100.0, 22.0);
    // Without a picker the button is disabled.
    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let (picked, list) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    assert!(glyphs(&list, harness.theme().colours.text_disabled) > 0);
    harness
        .context
        .set_picker(Some(Box::new(HostPicker { asked: Vec::new() })));
    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let (picked, _) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, Some(PathBuf::from("picked-folder")));
    assert_eq!(button.picked, Some(PathBuf::from("picked-folder")));
    // A cancelled file pick returns nothing and keeps the last path.
    button.kind = PickKind::File;
    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let (picked, _) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    assert_eq!(button.picked, Some(PathBuf::from("picked-folder")));
}

#[test]
fn eng_162_panes_in_a_frame_drag_their_divider_and_set_the_resize_pointer() {
    let mut harness = Harness::new();
    let mut panes = PaneTree::new(PaneId(1));
    panes.split(PaneId(1), Axis::Horizontal, 0.5, PaneId(2));
    let rect = Rect::from_size(804.0, 600.0);
    let (output, list) = harness.frame_output(move_to(401.0, 300.0), |ui| panes.show(ui, rect));
    assert_eq!(output.cursor, CursorShape::ResizeHorizontal);
    assert_eq!(
        output.value.pane(PaneId(1)),
        Some(Rect::new(0.0, 0.0, 400.0, 600.0))
    );
    let divider = harness.theme().colours.divider;
    assert!(fills(&list).contains(&([400.0, 0.0, 404.0, 600.0], divider)));
    harness.frame(press_at(401.0, 300.0), |ui| panes.show(ui, rect));
    let (layout, list) = harness.frame(held_at(202.0, 300.0), |ui| panes.show(ui, rect));
    assert_eq!(layout.pane(PaneId(1)), Some(Rect::new(0.0, 0.0, 200.0, 600.0)));
    let active = harness.theme().colours.divider_active;
    assert!(fills(&list).contains(&([200.0, 0.0, 204.0, 600.0], active)));
    let (output, _) = harness.frame_output(move_to(600.0, 300.0), |ui| panes.show(ui, rect));
    assert_eq!(output.cursor, CursorShape::Default);
    assert!(!panes.dragging());
}

#[test]
fn eng_163_api_version_is_the_engine_version() {
    let workspace = include_str!("../../../Cargo.toml");
    let version = workspace
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap();
    assert_eq!(API_VERSION, version);
}
