//! The viewer pane: a [`ViewportPane`] that shows the engine's embeddable viewport (ENG-160) in the
//! shell (ENG-162).
//!
//! A [`ViewerPane`] owns a [`cs_viewer::viewport::Viewport`]. The viewport needs the window's
//! [`cs_render::GpuDevice`], which exists only once the shell runs, so a pane made with
//! [`ViewerPane::new`] creates its viewport on its first rendered frame, on the device and for the
//! texture format of [`ViewportTarget`]. A host that already holds a device may build the viewport
//! itself and use [`ViewerPane::with_viewport`].
//!
//! Each frame the pane starts the load of a waiting subject or shows a finished one (a subject
//! loads on the viewport's loader thread over several frames, the subject shown before staying
//! drawn meanwhile; see [`cs_viewer::viewport`]), advances the subject by the time since its last
//! frame and draws it into the pane's texture at the pane's size. Input over the pane moves the
//! camera as the `cs-viewer` program does: dragging with the left or right button orbits, dragging
//! with the middle button pans and the wheel zooms. The host reaches the pane through
//! [`Viewports::get_mut`](crate::Viewports::get_mut) to change the subject, move the camera or
//! reload assets through [`ViewerPane::viewport_mut`].

use std::time::{Duration, Instant};

use cs_platform::window::PixelSize;
use cs_viewer::viewport::{Subject, Viewport, ViewportConfig, ViewportError, ViewportRect, ViewportState};

use crate::{
    geom::Rect,
    viewport::{PointerButton, ViewportInput, ViewportPane, ViewportTarget},
};

/// Radians the camera turns per pixel dragged, as in the `cs-viewer` program.
pub const ORBIT_RADIANS_PER_PIXEL: f32 = 0.006;

/// The longest time one frame advances the subject by, so a stalled frame does not jump.
const MAX_STEP: Duration = Duration::from_millis(250);

/// A camera move made by input over a viewer pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CameraMove {
    /// Turn about the camera's target by `yaw` and `pitch` radians ([`Viewport::orbit`]).
    Orbit { yaw: f32, pitch: f32 },
    /// Move sideways and up by a drag of `dx` and `dy` pixels ([`Viewport::pan`]).
    Pan { dx: f32, dy: f32 },
    /// Move towards the target by wheel steps ([`Viewport::zoom`]).
    Zoom { steps: f32 },
}

impl CameraMove {
    /// Applies the move to `viewport`'s camera.
    pub fn apply(self, viewport: &mut Viewport) {
        match self {
            Self::Orbit { yaw, pitch } => viewport.orbit(yaw, pitch),
            Self::Pan { dx, dy } => viewport.pan(dx, dy),
            Self::Zoom { steps } => viewport.zoom(steps),
        }
    }
}

/// Turns pane input into camera moves as the `cs-viewer` program does: a drag with the left or
/// right button held orbits, one with only the middle button held pans, and the wheel zooms.
#[derive(Debug, Clone, Default)]
pub struct CameraDrag {
    /// Left, middle, right.
    held: [bool; 3],
    last: Option<[f32; 2]>,
}

impl CameraDrag {
    /// The camera move `event` makes, if any.
    pub fn input(&mut self, event: &ViewportInput) -> Option<CameraMove> {
        match *event {
            ViewportInput::Button {
                button,
                pressed,
                position,
            } => {
                let [left, middle, right] = &mut self.held;
                *match button {
                    PointerButton::Left => left,
                    PointerButton::Middle => middle,
                    PointerButton::Right => right,
                } = pressed;
                self.last = Some(position);
                None
            }
            ViewportInput::PointerMoved { position } => {
                let [x, y] = self.last.replace(position)?;
                let [dx, dy] = [position[0] - x, position[1] - y];
                let [left, middle, right] = self.held;
                if dx == 0.0 && dy == 0.0 {
                    None
                } else if left || right {
                    Some(CameraMove::Orbit {
                        yaw: -dx * ORBIT_RADIANS_PER_PIXEL,
                        pitch: -dy * ORBIT_RADIANS_PER_PIXEL,
                    })
                } else if middle {
                    Some(CameraMove::Pan { dx, dy })
                } else {
                    None
                }
            }
            ViewportInput::PointerLeft => {
                self.last = None;
                None
            }
            ViewportInput::Wheel { steps: [_, y], .. } if y != 0.0 => Some(CameraMove::Zoom { steps: y }),
            ViewportInput::Wheel { .. } | ViewportInput::Key(_) => None,
        }
    }

    /// Whether a button is held over the pane.
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.held.contains(&true)
    }
}

#[derive(Debug)]
enum Inner {
    /// The viewport is created on the first rendered frame.
    Waiting(Box<ViewportConfig>),
    Ready(Box<Viewport>),
    /// The viewport could not be created; the pane draws a blank picture.
    Failed(ViewportError),
}

/// A viewport pane showing one subject of a package with the engine's own renderer (ENG-160,
/// ENG-162). See the module documentation.
#[derive(Debug)]
pub struct ViewerPane {
    inner: Inner,
    /// A subject set before the viewport exists.
    subject: Option<Subject>,
    drag: CameraDrag,
    last_frame: Option<Instant>,
    error: Option<ViewportError>,
    frames: u64,
}

impl ViewerPane {
    /// A pane whose viewport is made from `config` on its first rendered frame, on the window's
    /// device. `config.target_format` is replaced by the pane texture's format.
    #[must_use]
    pub fn new(config: ViewportConfig) -> Self {
        Self::from_inner(Inner::Waiting(Box::new(config)))
    }

    /// A pane showing a viewport the host made on the window's device for the shell's viewport
    /// texture format.
    #[must_use]
    pub fn with_viewport(viewport: Viewport) -> Self {
        Self::from_inner(Inner::Ready(Box::new(viewport)))
    }

    fn from_inner(inner: Inner) -> Self {
        Self {
            inner,
            subject: None,
            drag: CameraDrag::default(),
            last_frame: None,
            error: None,
            frames: 0,
        }
    }

    /// The viewport, once created.
    #[must_use]
    pub fn viewport(&self) -> Option<&Viewport> {
        match &self.inner {
            Inner::Ready(viewport) => Some(viewport),
            _ => None,
        }
    }

    /// The viewport, once created: to change its subject, camera or resolution, or to reload
    /// assets ([`Viewport::reload`]).
    pub fn viewport_mut(&mut self) -> Option<&mut Viewport> {
        match &mut self.inner {
            Inner::Ready(viewport) => Some(viewport),
            _ => None,
        }
    }

    /// Shows `subject` (see [`Viewport::set_subject`]). Before the viewport exists the pane keeps
    /// it and sets it on the new viewport.
    pub fn set_subject(&mut self, subject: Subject) {
        match &mut self.inner {
            Inner::Ready(viewport) => viewport.set_subject(subject),
            _ => self.subject = Some(subject),
        }
    }

    /// The subject's state; [`ViewportState::Empty`] before the viewport exists.
    #[must_use]
    pub fn state(&self) -> ViewportState {
        self.viewport()
            .map_or(ViewportState::Empty, |viewport| viewport.state().clone())
    }

    /// Why the last rendered frame showed no picture of the subject: the viewport could not be
    /// created, the subject failed to load or advance, or the draw failed. `None` after a frame
    /// without a failure. A failed load also stays in the viewport's state.
    #[must_use]
    pub fn error(&self) -> Option<&ViewportError> {
        match &self.inner {
            Inner::Failed(error) => Some(error),
            _ => self.error.as_ref(),
        }
    }

    /// Frames rendered.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The viewport for this frame, created on `target`'s device for its format when waiting.
    fn ready(&mut self, target: &ViewportTarget<'_>) -> Option<&mut Viewport> {
        if matches!(self.inner, Inner::Waiting(_)) {
            let Inner::Waiting(mut config) = std::mem::replace(
                &mut self.inner,
                Inner::Failed(ViewportError::Unsupported(String::new())),
            ) else {
                return None;
            };
            config.target_format = target.format;
            self.inner = match Viewport::new(target.gpu, *config) {
                Ok(mut viewport) => {
                    if let Some(subject) = self.subject.take() {
                        viewport.set_subject(subject);
                    }
                    Inner::Ready(Box::new(viewport))
                }
                Err(error) => {
                    tracing::warn!(%error, "viewer pane: the viewport could not be created");
                    Inner::Failed(error)
                }
            };
        }
        self.viewport_mut()
    }

    /// Loads, advances and draws the subject into the whole of `target`. Returns whether the
    /// viewport drew, and the frame's failure.
    fn draw(&mut self, target: &ViewportTarget<'_>, step: Duration) -> (bool, Option<ViewportError>) {
        let Some(viewport) = self.ready(target) else {
            return (false, None);
        };
        let [width, height] = target.size;
        let size = PixelSize::new(width, height);
        if viewport.resolution() != size {
            viewport.set_resolution(size);
        }
        // A subject's load starts, or a finished one is shown, in one update, and the subject advances in the next,
        // so it is drawn advanced.
        let loaded = if *viewport.state() == ViewportState::Loading {
            viewport.update(Duration::ZERO)
        } else {
            Ok(())
        };
        let advanced = viewport.update(step);
        let rect = ViewportRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        match viewport.render(target.view, rect) {
            Ok(()) => (true, loaded.and(advanced).err()),
            Err(error) => (false, Some(error)),
        }
    }
}

impl ViewportPane for ViewerPane {
    fn resize(&mut self, rect: Rect, _scale: f32) {
        if let Some(viewport) = self.viewport_mut() {
            viewport.set_resolution(PixelSize::new(rect.w as u32, rect.h as u32));
        }
    }

    fn input(&mut self, event: &ViewportInput) -> bool {
        let moved = self.drag.input(event);
        let Some(viewport) = self.viewport_mut() else {
            return false;
        };
        if let Some(moved) = moved {
            moved.apply(viewport);
        }
        moved.is_some() || matches!(event, ViewportInput::Button { .. })
    }

    fn render(&mut self, target: &mut ViewportTarget<'_>) {
        self.frames += 1;
        let now = Instant::now();
        let step = self
            .last_frame
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last))
            .min(MAX_STEP);
        self.last_frame = Some(now);
        let (drawn, error) = self.draw(target, step);
        self.error = error;
        if !drawn {
            // Nothing reached the texture this frame: show a blank picture, not stale memory.
            let _pass = target.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewer pane blank"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(button: PointerButton, pressed: bool, position: [f32; 2]) -> ViewportInput {
        ViewportInput::Button {
            button,
            pressed,
            position,
        }
    }

    fn moved(position: [f32; 2]) -> ViewportInput {
        ViewportInput::PointerMoved { position }
    }

    // ENG-162 with ENG-160: a viewer pane moves the camera as the viewer program does. A left or right drag orbits
    // by the drag times ORBIT_RADIANS_PER_PIXEL, a middle drag pans by the drag in pixels, the wheel zooms; moving
    // without a button, and keys, move nothing.
    #[test]
    fn eng_162_viewer_pane_input_orbits_pans_and_zooms_as_the_viewer_program() {
        let mut drag = CameraDrag::default();
        assert_eq!(drag.input(&moved([10.0, 10.0])), None);
        assert_eq!(drag.input(&moved([20.0, 15.0])), None);
        assert_eq!(drag.input(&button(PointerButton::Left, true, [20.0, 15.0])), None);
        assert!(drag.dragging());
        assert_eq!(
            drag.input(&moved([70.0, 5.0])),
            Some(CameraMove::Orbit {
                yaw: -50.0 * ORBIT_RADIANS_PER_PIXEL,
                pitch: 10.0 * ORBIT_RADIANS_PER_PIXEL,
            })
        );
        assert_eq!(drag.input(&moved([70.0, 5.0])), None);
        drag.input(&button(PointerButton::Left, false, [70.0, 5.0]));
        assert!(!drag.dragging());
        assert_eq!(drag.input(&moved([80.0, 5.0])), None);

        drag.input(&button(PointerButton::Right, true, [80.0, 5.0]));
        assert_eq!(
            drag.input(&moved([80.0, 25.0])),
            Some(CameraMove::Orbit {
                yaw: 0.0,
                pitch: -20.0 * ORBIT_RADIANS_PER_PIXEL,
            })
        );
        drag.input(&button(PointerButton::Right, false, [80.0, 25.0]));

        drag.input(&button(PointerButton::Middle, true, [80.0, 25.0]));
        assert_eq!(
            drag.input(&moved([65.0, 30.0])),
            Some(CameraMove::Pan { dx: -15.0, dy: 5.0 })
        );
        // The pointer left; the next move starts a new drag rather than jumping.
        drag.input(&ViewportInput::PointerLeft);
        assert_eq!(drag.input(&moved([5.0, 5.0])), None);
        assert_eq!(
            drag.input(&moved([6.0, 5.0])),
            Some(CameraMove::Pan { dx: 1.0, dy: 0.0 })
        );
        drag.input(&button(PointerButton::Middle, false, [6.0, 5.0]));

        assert_eq!(
            drag.input(&ViewportInput::Wheel {
                steps: [0.0, -2.0],
                position: [6.0, 5.0],
            }),
            Some(CameraMove::Zoom { steps: -2.0 })
        );
        assert_eq!(
            drag.input(&ViewportInput::Wheel {
                steps: [3.0, 0.0],
                position: [6.0, 5.0],
            }),
            None
        );
    }
}

#[cfg(test)]
#[cfg(feature = "gpu")]
mod gpu_tests;
