//! Tests across the shell: the theme, viewports, the picker hook, panes in a frame, the frame
//! timer, the version.

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use cs_platform::window::CursorShape;
use cs_ui::{
    draw::{GlyphAtlasUpdate, UiTexture},
    input::{LogicalKey, NamedKey},
};

use crate::{
    API_VERSION, Axis, Button, DEFAULT_FRAME_THRESHOLD, PaneId, PaneTree, PickButton, PickKind, PickRequest,
    Picker, PointerButton, Rect, SolidColourPane, ViewportInput, ViewportPane, ViewportTarget,
    picker::PICK_THREAD,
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

/// The longest a test waits for a pick thread.
const PICK_WAIT: Duration = Duration::from_secs(10);

/// Runs frames with the pointer resting over the button until its pick is answered; returns what
/// the frame that found the answer returned, and how many frames that took.
fn answered(harness: &mut Harness, button: &mut PickButton, rect: Rect) -> (Option<PathBuf>, usize) {
    let deadline = Instant::now() + PICK_WAIT;
    let mut frames = 0;
    while button.is_waiting() {
        assert!(Instant::now() < deadline, "the pick was never answered");
        frames += 1;
        let (picked, _) = harness.frame(move_to(10.0, 10.0), |ui| button.show(ui, rect));
        if picked.is_some() {
            assert!(!button.is_waiting());
            return (picked, frames);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    (None, frames)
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
    // The answer arrives in a later frame.
    assert_eq!(picked, None);
    assert!(button.is_waiting());
    let (picked, _) = answered(&mut harness, &mut button, rect);
    assert_eq!(picked, Some(PathBuf::from("picked-folder")));
    assert_eq!(button.picked, Some(PathBuf::from("picked-folder")));
    // A cancelled file pick returns nothing and keeps the last path.
    button.kind = PickKind::File;
    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let (picked, _) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    assert_eq!(answered(&mut harness, &mut button, rect).0, None);
    assert!(!button.is_waiting());
    assert_eq!(button.picked, Some(PathBuf::from("picked-folder")));
}

/// A host picker that holds each pick open until the test releases it, as a native dialog does
/// until the user chooses, and reports the thread it is asked on.
struct HeldPicker {
    calls: Arc<AtomicUsize>,
    asked_on: mpsc::Sender<Option<String>>,
    release: mpsc::Receiver<PathBuf>,
}

impl HeldPicker {
    fn hold(&mut self) -> Option<PathBuf> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .asked_on
            .send(std::thread::current().name().map(str::to_owned));
        self.release.recv_timeout(PICK_WAIT).ok()
    }
}

impl Picker for HeldPicker {
    fn pick_folder(&mut self, _request: &PickRequest) -> Option<PathBuf> {
        self.hold()
    }

    fn pick_file(&mut self, _request: &PickRequest) -> Option<PathBuf> {
        self.hold()
    }
}

// ENG-162 (Q-1831): a pick button asks the host's picker off the UI thread. With the picker's
// dialog held open, the frame of the click returns at once, the button shows it is waiting (its
// label ends in an ellipsis, disabled), a second click asks nothing and `Ui::pick` refuses a second
// pick; the chosen path arrives in a later frame, once.
#[test]
fn eng_162_pick_button_asks_off_the_ui_thread_and_delivers_the_path_in_a_later_frame() {
    let mut harness = Harness::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let (asked_on, asked) = mpsc::channel();
    let (release, released) = mpsc::channel();
    harness.context.set_picker(Some(Box::new(HeldPicker {
        calls: Arc::clone(&calls),
        asked_on,
        release: released,
    })));
    let request = PickRequest::default();
    let mut button = PickButton::new("Browse", PickKind::Folder, request.clone());
    let rect = Rect::new(0.0, 0.0, 100.0, 22.0);

    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let started = Instant::now();
    let (picked, _) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the click's frame waited {:?} for the picker",
        started.elapsed()
    );
    assert_eq!(picked, None);
    assert!(button.is_waiting());
    let thread = asked.recv_timeout(PICK_WAIT).expect("the picker was never asked");
    assert_eq!(
        thread.as_deref(),
        Some(PICK_THREAD),
        "the picker was asked on the UI thread"
    );

    // While the dialog is open: frames return, the button waits and draws disabled with an
    // ellipsis, a second click asks nothing, and `Ui::pick` refuses a second pick.
    let colours = harness.theme().colours;
    let (picked, list) = harness.frame(move_to(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    assert_eq!(glyphs(&list, colours.text), 0);
    assert_eq!(
        glyphs(&list, colours.text_disabled),
        "Browse".len() + PickButton::WAITING.chars().count()
    );
    harness.frame(press_at(10.0, 10.0), |ui| button.show(ui, rect));
    let (picked, _) = harness.frame(release_at(10.0, 10.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    let (second, picking) = harness
        .frame(move_to(500.0, 500.0), |ui| {
            (ui.pick(PickKind::File, &request).is_some(), ui.picking())
        })
        .0;
    assert!(!second, "a second pick opened while one was open");
    assert!(picking);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the picker was asked twice");
    assert!(button.is_waiting());

    release.send(PathBuf::from("chosen")).unwrap();
    let (picked, frames) = answered(&mut harness, &mut button, rect);
    assert_eq!(picked, Some(PathBuf::from("chosen")));
    assert!(frames >= 1);
    assert_eq!(button.picked, Some(PathBuf::from("chosen")));
    // Delivered once; the button is usable again and draws its label alone.
    let (picked, list) = harness.frame(move_to(500.0, 500.0), |ui| button.show(ui, rect));
    assert_eq!(picked, None);
    assert_eq!(glyphs(&list, colours.text), "Browse".len());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!harness.frame(move_to(500.0, 500.0), |ui| ui.picking()).0);
}

// ENG-162 (Q-1831): the frame timer splits each frame's time and records (and logs) a frame over
// the threshold, the host's callback time counted as host time; a fast frame records nothing, and
// the host's threshold replaces the 100 ms default.
#[test]
fn eng_162_frame_timer_records_a_frame_over_the_threshold_with_the_host_time() {
    const SLEEP: Duration = Duration::from_millis(150);
    let mut harness = Harness::new();
    assert_eq!(DEFAULT_FRAME_THRESHOLD, Duration::from_millis(100));
    assert_eq!(harness.context.frame_threshold(), DEFAULT_FRAME_THRESHOLD);
    assert_eq!(harness.context.last_frame_times(), None);

    // A fast frame.
    harness.frame(move_to(0.0, 0.0), |_| {});
    let fast = harness.context.end_frame().unwrap();
    assert!(fast.total < DEFAULT_FRAME_THRESHOLD, "{fast:?}");
    assert_eq!(harness.context.slow_frames(), 0);
    assert_eq!(harness.context.last_slow_frame(), None);

    // A host callback that sleeps past the threshold.
    harness.frame(move_to(0.0, 0.0), |_| std::thread::sleep(SLEEP));
    let slow = harness.context.end_frame().unwrap();
    assert_eq!(harness.context.slow_frames(), 1);
    assert_eq!(harness.context.last_slow_frame(), Some(slow));
    assert_eq!(harness.context.last_frame_times(), Some(slow));
    assert!(slow.host >= SLEEP, "{slow:?}");
    assert!(slow.layout < SLEEP, "{slow:?}");
    assert!(slow.total >= slow.host + slow.layout, "{slow:?}");
    assert_eq!(harness.context.end_frame(), None, "a frame ended twice");

    // The host raises the threshold from a frame; the same sleep is no longer slow. A frame the
    // host does not end is ended by the next one.
    harness.frame(move_to(0.0, 0.0), |ui| {
        ui.set_frame_threshold(Duration::from_secs(10));
        std::thread::sleep(SLEEP);
    });
    let (ended, _) = harness.frame(move_to(0.0, 0.0), |ui| ui.last_frame_times());
    assert!(ended.is_some_and(|times| times.host >= SLEEP), "{ended:?}");
    assert_eq!(harness.context.frame_threshold(), Duration::from_secs(10));
    assert_eq!(harness.context.slow_frames(), 1);
    // A threshold under the frame makes it slow again.
    harness.context.set_frame_threshold(Duration::from_millis(1));
    harness.frame(move_to(0.0, 0.0), |_| {
        std::thread::sleep(Duration::from_millis(5))
    });
    harness.context.end_frame();
    assert_eq!(harness.context.slow_frames(), 2);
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
