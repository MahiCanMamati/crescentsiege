//! The viewport's own scene image, in the working colour format, and the final pass that encodes it into a
//! rectangle of the host's target as the engine's display pass encodes a window's frame (REN-010, REN-011).

use cs_engine::scene::CLEAR;
use cs_platform::window::PixelSize;
use cs_render::{ColourPipeline, GpuDevice, RenderOptions};

use super::{ViewportError, ViewportFrame, ViewportRect};

pub(super) struct Compose {
    options: RenderOptions,
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    image: Option<Image>,
}

struct Image {
    size: PixelSize,
    view: wgpu::TextureView,
    multisampled: Option<wgpu::TextureView>,
    group: wgpu::BindGroup,
}

impl Compose {
    pub(super) fn new(gpu: &GpuDevice, options: RenderOptions, format: wgpu::TextureFormat) -> Self {
        let device = gpu.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewport composition"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compose.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("viewport composition"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("fullscreen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("compose"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[
                        (
                            "linear_scene",
                            f64::from(options.color_pipeline == ColourPipeline::Linear),
                        ),
                        ("srgb_output", f64::from(format.is_srgb())),
                        ("brightness", f64::from(options.brightness.exponent())),
                    ],
                    ..Default::default()
                },
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            options,
            format,
            pipeline,
            image: None,
        }
    }

    /// Refuses a target the final pass cannot draw into: not a single-sampled render attachment of the viewport's
    /// format, or smaller than the rectangle.
    pub(super) fn check_target(
        &self,
        target: &wgpu::TextureView,
        rect: ViewportRect,
    ) -> Result<(), ViewportError> {
        let texture = target.texture();
        if !texture.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT) || texture.sample_count() != 1 {
            return Err(ViewportError::Render(
                "the target is not a single-sampled render attachment".to_owned(),
            ));
        }
        if texture.format().remove_srgb_suffix() != self.format.remove_srgb_suffix() {
            return Err(ViewportError::Render(format!(
                "the target is {:?}, the viewport draws {:?}",
                texture.format(),
                self.format
            )));
        }
        let right = rect.x.checked_add(rect.width);
        let bottom = rect.y.checked_add(rect.height);
        if right.is_none_or(|right| right > texture.width())
            || bottom.is_none_or(|bottom| bottom > texture.height())
        {
            return Err(ViewportError::Render(format!(
                "the rectangle {rect:?} is outside the {}x{} target",
                texture.width(),
                texture.height()
            )));
        }
        Ok(())
    }

    fn image(&mut self, gpu: &GpuDevice, size: PixelSize) -> &Image {
        let image = match self.image.take() {
            Some(image) if image.size == size => image,
            _ => self.new_image(gpu, size),
        };
        self.image.insert(image)
    }

    fn new_image(&self, gpu: &GpuDevice, size: PixelSize) -> Image {
        let device = gpu.device();
        let format = self.options.color_pipeline.scene_format();
        let samples = self.options.multisampling.sample_count();
        let texture = |label, sample_count, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.width,
                        height: size.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let view = texture(
            "viewport scene image",
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let multisampled = (samples > 1).then(|| {
            texture(
                "viewport multisampled scene image",
                samples,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("viewport scene image"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        Image {
            size,
            view,
            multisampled,
            group,
        }
    }

    /// Draws `frame` into the scene image of `size`, then encodes the image into `rect` of `target`.
    pub(super) fn render(
        &mut self,
        gpu: &GpuDevice,
        frame: ViewportFrame,
        target: &wgpu::TextureView,
        rect: ViewportRect,
        size: PixelSize,
    ) -> Result<(), ViewportError> {
        let pipeline = self.pipeline.clone();
        let image = self.image(gpu, size);
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("viewport"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: image.multisampled.as_ref().unwrap_or(&image.view),
                    depth_slice: None,
                    resolve_target: image.multisampled.as_ref().map(|_| &image.view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: if image.multisampled.is_some() {
                            wgpu::StoreOp::Discard
                        } else {
                            wgpu::StoreOp::Store
                        },
                    },
                })],
                ..Default::default()
            });
            frame.draw(&mut pass);
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport composition"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport(
                rect.x as f32,
                rect.y as f32,
                rect.width as f32,
                rect.height as f32,
                0.0,
                1.0,
            );
            pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &image.group, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue().submit([encoder.finish()]);
        if gpu.is_healthy() {
            Ok(())
        } else {
            Err(ViewportError::Render("the GPU device failed".to_owned()))
        }
    }
}
