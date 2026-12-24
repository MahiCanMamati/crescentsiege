//! The login scene's images (GST-040A): screen quads drawn after the clear and before any 3D, without depth, with
//! their texture's colour only.

use cs_pack_core::AssetId;
use cs_platform::window::PixelSize;
use cs_render::{GpuDevice, LoadState, RenderOptions, TextureHandle, passes::DEPTH_FORMAT};
use wgpu::util::DeviceExt as _;

use super::descriptor::SceneImage;
use crate::assets::{Assets, LOAD_TIMEOUT, Result};

/// The grid image positions and sizes are authored on.
const GRID: [f64; 2] = [1024.0, 768.0];

/// Bytes per vertex: a clip-space position and a texture coordinate.
const STRIDE: u64 = 16;

/// GST-040A: the pixel rectangle `[left, top, width, height]` of an image at `at` with `scale`, of a texture
/// `texture` texels in size, in a viewport of `size`: its top-left at (x · W ÷ 1024, y · H ÷ 768), its size
/// (width · W ÷ 1024 · scale, height · H ÷ 768 · scale).
pub(crate) fn image_rect(at: [f64; 2], scale: f64, texture: [u32; 2], size: PixelSize) -> [f64; 4] {
    let [grid_w, grid_h] = GRID;
    let [sx, sy] = [f64::from(size.width) / grid_w, f64::from(size.height) / grid_h];
    let [x, y] = at;
    let [tw, th] = texture.map(f64::from);
    [x * sx, y * sy, tw * sx * scale, th * sy * scale]
}

#[derive(Debug)]
struct Image {
    texture: TextureHandle,
    at: [f64; 2],
    scale: f64,
    /// A failed texture is logged once.
    reported: std::cell::Cell<bool>,
}

/// The scene's images and the pipeline that draws them into the scene pass.
#[derive(Debug)]
pub(crate) struct SceneImages {
    images: Vec<Image>,
    drawer: Option<Drawer>,
}

#[derive(Debug)]
struct Drawer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

/// One frame's image draws, recorded at the start of the scene pass.
#[derive(Debug, Default)]
pub struct PreparedImages {
    draws: Option<(wgpu::Buffer, Vec<wgpu::BindGroup>)>,
    pipeline: Option<wgpu::RenderPipeline>,
}

impl SceneImages {
    /// No images: a select scene's.
    pub(crate) fn none() -> Self {
        Self {
            images: Vec::new(),
            drawer: None,
        }
    }

    /// Requests the images' textures. A texture the release lacks is logged and its image skipped (GST-040A). A host
    /// without a worker pool waits for them, so they show from the first frame.
    pub(crate) fn load(
        assets: &mut Assets,
        scene: &str,
        images: &[SceneImage],
        options: RenderOptions,
    ) -> Result<Self> {
        let mut loaded = Vec::new();
        for image in images {
            let id = match image.texture.parse::<AssetId>() {
                Ok(id) if assets.resolver.get(&id).is_some() => id,
                _ => {
                    tracing::warn!(scene, texture = %image.texture, "login scene image skipped: missing texture");
                    continue;
                }
            };
            loaded.push(Image {
                texture: assets.textures.load(id),
                at: image.at,
                scale: image.scale,
                reported: std::cell::Cell::new(false),
            });
        }
        if loaded.is_empty() {
            return Ok(Self::none());
        }
        if assets.tasks.is_none() {
            assets.textures.finish_pending(LOAD_TIMEOUT)?;
        }
        Ok(Self {
            images: loaded,
            drawer: Some(Drawer::new(&assets.gpu, options)),
        })
    }

    /// The draws of the images whose textures are ready, for a viewport of `size`. A failed texture is logged once
    /// and its image skipped.
    pub(crate) fn prepare(&self, gpu: &GpuDevice, size: PixelSize) -> PreparedImages {
        let Some(drawer) = &self.drawer else {
            return PreparedImages::default();
        };
        let mut vertices = Vec::new();
        let mut groups = Vec::new();
        for image in &self.images {
            if image.texture.state() == LoadState::Failed && !image.reported.replace(true) {
                tracing::warn!(texture = %image.texture.id(), "login scene image skipped: its texture failed");
            }
            let Some(info) = image.texture.info() else {
                continue;
            };
            let [left, top, width, height] = image_rect(
                image.at,
                image.scale,
                [info.source_width, info.source_height],
                size,
            );
            let [w, h] = [f64::from(size.width), f64::from(size.height)];
            let x = |px: f64| (px / w * 2.0 - 1.0) as f32;
            let y = |py: f64| (1.0 - py / h * 2.0) as f32;
            let (x0, x1, y0, y1) = (x(left), x(left + width), y(top), y(top + height));
            for [px, py, u, v] in [
                [x0, y0, 0.0, 0.0],
                [x1, y0, 1.0, 0.0],
                [x0, y1, 0.0, 1.0],
                [x0, y1, 0.0, 1.0],
                [x1, y0, 1.0, 0.0],
                [x1, y1, 1.0, 1.0],
            ] {
                vertices.extend([px, py, u, v].into_iter().flat_map(f32::to_le_bytes));
            }
            let view = image.texture.view();
            groups.push(gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene image"),
                layout: &drawer.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&drawer.sampler),
                    },
                ],
            }));
        }
        if groups.is_empty() {
            return PreparedImages::default();
        }
        let buffer = gpu
            .device()
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("scene images"),
                contents: &vertices,
                usage: wgpu::BufferUsages::VERTEX,
            });
        PreparedImages {
            draws: Some((buffer, groups)),
            pipeline: Some(drawer.pipeline.clone()),
        }
    }
}

impl PreparedImages {
    /// Records the images, in descriptor order, into the scene pass.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let (Some((buffer, groups)), Some(pipeline)) = (&self.draws, &self.pipeline) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_vertex_buffer(0, buffer.slice(..));
        for (index, group) in (0_u32..).zip(groups) {
            pass.set_bind_group(0, group, &[]);
            pass.draw(index * 6..index * 6 + 6, 0..1);
        }
    }
}

impl Drawer {
    fn new(gpu: &GpuDevice, options: RenderOptions) -> Self {
        let device = gpu.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("images.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene image"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene image"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene images"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: STRIDE,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2],
                })],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            // Drawn before any 3D, the images neither test nor write depth.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: options.multisampling.sample_count(),
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: options.color_pipeline.scene_format(),
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene image"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GST-040A: an image's rectangle scales with the viewport from the 1024 × 768 grid, its size by `scale` too.
    #[test]
    fn gst_040a_image_rectangle_follows_the_viewport_at_two_sizes() {
        let at = [100.0, 50.0];
        assert_eq!(
            image_rect(at, 1.3, [128, 64], PixelSize::new(1024, 768)),
            [100.0, 50.0, 128.0 * 1.3, 64.0 * 1.3]
        );
        let [left, top, width, height] = image_rect(at, 1.3, [128, 64], PixelSize::new(1920, 1080));
        assert_eq!([left, top], [100.0 * 1920.0 / 1024.0, 50.0 * 1080.0 / 768.0]);
        assert!((width - 128.0 * 1920.0 / 1024.0 * 1.3).abs() < 1e-9, "{width}");
        assert!((height - 64.0 * 1080.0 / 768.0 * 1.3).abs() < 1e-9, "{height}");
        assert_eq!(
            image_rect([512.0, 384.0], 2.0, [64, 48], PixelSize::new(128, 96)),
            [64.0, 48.0, 16.0, 12.0]
        );
    }
}
