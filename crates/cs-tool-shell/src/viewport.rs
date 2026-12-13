//! Viewport panes: rectangles of the window that any renderer draws into (ENG-162).
//!
//! A [`ViewportPane`] renders into its own texture, the size of its rectangle in physical pixels;
//! the shell then draws that texture as part of the UI. Input over the pane reaches it in
//! coordinates relative to the pane's top-left corner.

use std::any::Any;

use cs_render::GpuDevice;
use cs_ui::{
    draw::UiTexture,
    input::{KeyEvent, KeyboardEvent, MouseButtonState},
};

use crate::{
    geom::Rect,
    ui::{Ui, WidgetId},
};

/// The prefix of the texture IDs viewport images use in the draw list.
pub const VIEWPORT_TEXTURE_PREFIX: &str = "tool-shell/viewport/";

/// A viewport added to the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewportId(u32);

impl ViewportId {
    /// The texture ID of this viewport's image in the draw list.
    #[must_use]
    pub fn texture(self) -> String {
        format!("{VIEWPORT_TEXTURE_PREFIX}{}", self.0)
    }
}

/// A mouse button, as a viewport sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Middle,
    Right,
}

/// Input for a viewport. Positions are in physical pixels from the pane's top-left corner.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewportInput {
    PointerMoved {
        position: [f32; 2],
    },
    /// The pointer left the pane (and no button is held on it).
    PointerLeft,
    /// A button went down over the pane, or up after going down over it.
    Button {
        button: PointerButton,
        pressed: bool,
        position: [f32; 2],
    },
    /// Wheel steps over the pane; positive `y` is away from the user.
    Wheel {
        steps: [f32; 2],
        position: [f32; 2],
    },
    /// A key, while the pane has the keyboard focus (it gets it when clicked).
    Key(KeyEvent),
}

/// Where a viewport draws: its own texture, sized to the pane, and an encoder the shell submits.
#[derive(Debug)]
pub struct ViewportTarget<'a> {
    /// The engine device the window renders with, for renderers built on it (such as a
    /// [`ViewerPane`](crate::ViewerPane)'s viewport). `device` and `queue` are its device and queue.
    pub gpu: &'a GpuDevice,
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// The pane's texture. The shell draws it as is, with no blending against the window.
    pub view: &'a wgpu::TextureView,
    pub format: wgpu::TextureFormat,
    /// Width and height in physical pixels.
    pub size: [u32; 2],
}

/// A renderer embedded in a pane. A host gets its pane back by type with [`Viewports::get_mut`].
pub trait ViewportPane: Any {
    /// The pane moved or changed size. `rect` is in physical window pixels; `scale` is the UI
    /// scale.
    fn resize(&mut self, rect: Rect, scale: f32);

    /// Input over the pane. Returns whether the pane used it.
    fn input(&mut self, event: &ViewportInput) -> bool {
        let _ = event;
        false
    }

    /// Draws the pane's image for this frame into `target.view`.
    fn render(&mut self, target: &mut ViewportTarget<'_>);
}

/// A pane filled with one colour: the smallest viewport, for tests and examples. It records the
/// input it gets so a host can show it.
#[derive(Debug, Clone, PartialEq)]
pub struct SolidColourPane {
    /// Packed ARGB in the sRGB colour space.
    pub colour: u32,
    /// The last rectangle and scale from `resize`.
    pub rect: Rect,
    pub scale: f32,
    /// Input events received, oldest first; the newest 64 are kept.
    pub events: Vec<ViewportInput>,
    /// Frames rendered.
    pub frames: u64,
}

impl SolidColourPane {
    #[must_use]
    pub fn new(colour: u32) -> Self {
        Self {
            colour,
            rect: Rect::default(),
            scale: 1.0,
            events: Vec::new(),
            frames: 0,
        }
    }

    /// The fill colour as the clear colour of a texture in `format`.
    #[must_use]
    pub fn clear_colour(&self, format: wgpu::TextureFormat) -> wgpu::Color {
        let [alpha, red, green, blue] = self.colour.to_be_bytes();
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            // An sRGB texture stores what it is given in linear light, so pass linear values.
            if format.is_srgb() {
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            } else {
                value
            }
        };
        wgpu::Color {
            r: channel(red),
            g: channel(green),
            b: channel(blue),
            a: f64::from(alpha) / 255.0,
        }
    }
}

impl ViewportPane for SolidColourPane {
    fn resize(&mut self, rect: Rect, scale: f32) {
        self.rect = rect;
        self.scale = scale;
    }

    fn input(&mut self, event: &ViewportInput) -> bool {
        if self.events.len() >= 64 {
            self.events.remove(0);
        }
        self.events.push(event.clone());
        true
    }

    fn render(&mut self, target: &mut ViewportTarget<'_>) {
        self.frames += 1;
        let clear = self.clear_colour(target.format);
        let _pass = target.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("solid colour viewport"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
}

struct Slot {
    pane: Box<dyn ViewportPane>,
    focus: WidgetId,
    rect: Option<Rect>,
    scale: f32,
    shown: bool,
    pointer: Option<[f32; 2]>,
    inside: bool,
    held: [bool; 3],
    texture: Option<PaneTexture>,
}

struct PaneTexture {
    // Kept alive with its view.
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: [u32; 2],
    format: wgpu::TextureFormat,
}

/// The shell's viewport panes.
#[derive(Default)]
pub struct Viewports {
    slots: Vec<Slot>,
}

impl std::fmt::Debug for Viewports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.slots.iter().map(|slot| (slot.rect, slot.shown)))
            .finish()
    }
}

impl Viewports {
    /// Adds a pane; it is drawn in frames that call [`Ui::viewport`] with its ID.
    pub fn add(&mut self, pane: Box<dyn ViewportPane>) -> ViewportId {
        let id = ViewportId(u32::try_from(self.slots.len()).unwrap_or(u32::MAX));
        self.slots.push(Slot {
            pane,
            focus: WidgetId::next(),
            rect: None,
            scale: 1.0,
            shown: false,
            pointer: None,
            inside: false,
            held: [false; 3],
            texture: None,
        });
        id
    }

    /// The pane behind an ID.
    pub fn pane_mut(&mut self, id: ViewportId) -> Option<&mut (dyn ViewportPane + 'static)> {
        Some(self.slot_mut(id)?.pane.as_mut())
    }

    /// The pane behind an ID, if it is a `T`.
    #[must_use]
    pub fn get<T: ViewportPane>(&self, id: ViewportId) -> Option<&T> {
        let pane: &dyn Any = self.slots.get(usize::try_from(id.0).ok()?)?.pane.as_ref();
        pane.downcast_ref()
    }

    /// The pane behind an ID, if it is a `T`: how a host reaches its own pane type, such as a
    /// [`ViewerPane`](crate::ViewerPane)'s viewport, after adding it.
    pub fn get_mut<T: ViewportPane>(&mut self, id: ViewportId) -> Option<&mut T> {
        let pane: &mut dyn Any = self.slot_mut(id)?.pane.as_mut();
        pane.downcast_mut()
    }

    fn slot_mut(&mut self, id: ViewportId) -> Option<&mut Slot> {
        self.slots.get_mut(usize::try_from(id.0).ok()?)
    }

    pub(crate) fn begin_frame(&mut self) {
        for slot in &mut self.slots {
            slot.shown = false;
        }
    }

    /// The panes shown this frame, with their rectangles.
    pub fn shown(&self) -> impl Iterator<Item = (ViewportId, Rect)> + '_ {
        (0_u32..)
            .zip(&self.slots)
            .filter(|(_, slot)| slot.shown)
            .filter_map(|(id, slot)| Some((ViewportId(id), slot.rect?)))
    }

    /// Renders every pane shown this frame into its texture, in one submission. Call after the
    /// frame and before preparing the UI draw list. `gpu` is the device the window renders with;
    /// `format` is the texture format the UI renderer samples in the window's colour space.
    pub fn render(&mut self, gpu: &GpuDevice, format: wgpu::TextureFormat) {
        let (device, queue) = (gpu.device(), gpu.queue());
        let limit = device.limits().max_texture_dimension_2d;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("tool shell viewports"),
        });
        let mut rendered = false;
        for slot in self.slots.iter_mut().filter(|slot| slot.shown) {
            let Some(rect) = slot.rect else { continue };
            let size = [rect.w as u32, rect.h as u32].map(|side| side.min(limit));
            if size.contains(&0) {
                continue;
            }
            let Slot { pane, texture, .. } = slot;
            if texture
                .as_ref()
                .is_none_or(|texture| texture.size != size || texture.format != format)
            {
                *texture = Some(create_texture(device, size, format));
            }
            let Some(texture) = texture.as_ref() else { continue };
            let mut target = ViewportTarget {
                gpu,
                device,
                queue,
                encoder: &mut encoder,
                view: &texture.view,
                format,
                size,
            };
            pane.render(&mut target);
            rendered = true;
        }
        if rendered {
            queue.submit([encoder.finish()]);
        }
    }

    /// The image of a viewport texture ID from the draw list, once rendered.
    #[must_use]
    pub fn texture_view(&self, texture: &str) -> Option<wgpu::TextureView> {
        let index: usize = texture.strip_prefix(VIEWPORT_TEXTURE_PREFIX)?.parse().ok()?;
        Some(self.slots.get(index)?.texture.as_ref()?.view.clone())
    }
}

fn create_texture(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    format: wgpu::TextureFormat,
) -> PaneTexture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tool shell viewport"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        // Copyable, so a host or a test can read a pane's picture back.
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    PaneTexture {
        _texture: texture,
        view,
        size: [width, height],
        format,
    }
}

impl Ui<'_> {
    /// Shows viewport `id` in `rect`: tells the pane its size, passes it the input over it and
    /// draws its image. Returns whether the pointer is over it.
    pub fn viewport(&mut self, id: ViewportId, rect: Rect) -> bool {
        let rect = Rect::new(rect.x.round(), rect.y.round(), rect.w.round(), rect.h.round());
        let scale = self.scale();
        let hovered = self.hovered(rect);
        let pointer = self.pointer();
        let input = self.input().clone();
        let Some(slot) = self.viewports.slot_mut(id) else {
            return false;
        };
        slot.shown = true;
        if slot.rect != Some(rect) || slot.scale != scale {
            slot.pane.resize(rect, scale);
            slot.rect = Some(rect);
            slot.scale = scale;
        }
        let focus = slot.focus;
        let relative = pointer.map(|[x, y]| [x - rect.x, y - rect.y]);
        let mut events = Vec::new();
        let captured = slot.held.contains(&true);
        if let Some(position) = relative.filter(|_| hovered || captured) {
            if slot.pointer != Some(position) {
                events.push(ViewportInput::PointerMoved { position });
            }
            slot.inside = true;
        } else if slot.inside {
            events.push(ViewportInput::PointerLeft);
            slot.inside = false;
        }
        slot.pointer = relative;
        let mut clicked = false;
        let buttons = [
            (PointerButton::Left, input.left),
            (PointerButton::Middle, input.middle),
            (PointerButton::Right, input.right),
        ];
        for ((button, state), held) in buttons.into_iter().zip(&mut slot.held) {
            let MouseButtonState { press, release, .. } = state;
            let position = relative.unwrap_or_default();
            if press && hovered {
                *held = true;
                clicked = true;
                events.push(ViewportInput::Button {
                    button,
                    pressed: true,
                    position,
                });
            } else if release && *held {
                *held = false;
                events.push(ViewportInput::Button {
                    button,
                    pressed: false,
                    position,
                });
            }
        }
        if clicked {
            self.focus(focus);
        }
        let steps = self.take_wheel(rect);
        if steps != [0.0; 2] {
            events.push(ViewportInput::Wheel {
                steps,
                position: relative.unwrap_or_default(),
            });
        }
        events.extend(self.take_keys(focus).into_iter().filter_map(|event| match event {
            KeyboardEvent::Key(key) => Some(ViewportInput::Key(key)),
            _ => None,
        }));
        if let Some(slot) = self.viewports.slot_mut(id) {
            for event in &events {
                slot.pane.input(event);
            }
        }
        let [w, h] = [rect.w, rect.h];
        self.painter()
            .image(rect, UiTexture::Asset(id.texture()), [0.0, 0.0, w, h]);
        hovered
    }
}
