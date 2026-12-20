//! World-space target shape and the ground-conforming ring (HUD-059, HUD-060).

use std::time::Duration;

use cs_formats::{
    mesh::Material,
    shape::{ShapeAsset, Transform},
};
use cs_profile::engine::hud::{MarkerClass, RingGround};
use glam::{Mat4, Vec3, Vec3Swizzles};
use wgpu::util::DeviceExt as _;

use crate::{
    ColourPipeline, GpuDevice, RenderError, TextureCache,
    material::{MaterialClock, MaterialTextures, MaterialViews},
    mesh::{MeshHandle, MeshLoadError, MeshVertexLayout, pack_vertices},
    passes::{ClassicFrame, Draw, DrawKind, DrawRange, IndexDraw},
};

#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub position: Vec3,
    pub scale: Vec3,
    pub lift: f32,
    pub ring_ground: RingGround,
}

impl Placement {
    pub fn character(position: Vec3, radius: f32, height: f32, class: MarkerClass) -> Self {
        Self {
            position,
            scale: Vec3::new(radius * class.width, height * class.height, radius * class.width),
            lift: class.lift,
            ring_ground: class.ring_ground,
        }
    }

    pub fn object(position: Vec3, bounds_size: Vec3) -> Self {
        let width = bounds_size.xz().length();
        Self {
            position,
            scale: Vec3::new(width, bounds_size.y, width),
            lift: 0.1,
            ring_ground: RingGround::Vertex,
        }
    }

    fn ring_vertex(self, local: Vec3, centre: Option<f32>, ground: &impl Fn(Vec3) -> Option<f32>) -> Vec3 {
        let mut vertex = self.position + self.scale * local;
        let sample = self.position + Vec3::new(local.x, 0.0, local.z) * self.scale.y;
        let height = match self.ring_ground {
            RingGround::Centre => centre,
            RingGround::Vertex => ground(sample),
        };
        vertex.y = height.unwrap_or(self.position.y) + self.lift;
        vertex
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MarkerError {
    #[error(transparent)]
    Asset(#[from] cs_pack_core::AssetIdError),
    #[error(transparent)]
    Pose(#[from] cs_formats::shape::EvaluationError),
    #[error(transparent)]
    Buffer(#[from] MeshLoadError),
}

#[derive(Debug)]
pub struct Marker {
    shape: ShapeAsset,
    mesh: MeshHandle,
    materials: Vec<MaterialTextures>,
    colour_pipeline: ColourPipeline,
}

impl Marker {
    pub fn new(
        shape: ShapeAsset,
        mesh: MeshHandle,
        textures: &mut TextureCache,
    ) -> Result<Self, MarkerError> {
        let materials = shape
            .mesh_asset()
            .materials()
            .iter()
            .map(|material| MaterialTextures::load(material, textures))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            shape,
            mesh,
            materials,
            colour_pipeline: textures.config().color_pipeline,
        })
    }

    pub fn prepare(
        &self,
        gpu: &GpuDevice,
        placement: Placement,
        ring_part: usize,
        age: Duration,
        camera: Vec3,
        ground: impl Fn(Vec3) -> Option<f32>,
    ) -> Result<PreparedMarker<'_>, MarkerError> {
        let mut result = PreparedMarker { parts: Vec::new() };
        let Some(mesh) = self.mesh.asset() else {
            return Ok(result);
        };
        let models = part_models(&self.shape, placement, age, camera)?;
        let source = self.shape.mesh_asset();
        for (index, (part, (model, local_model))) in self.shape.parts().iter().zip(models).enumerate() {
            let Some(((cpu, gpu_mesh), material)) = source
                .meshes()
                .get(part.mesh)
                .zip(mesh.meshes.get(part.mesh))
                .zip(mesh.materials.get(part.material))
            else {
                continue;
            };
            let ring = index == ring_part
                && cpu
                    .primitives
                    .iter()
                    .map(|primitive| primitive.positions.len())
                    .sum::<usize>()
                    == 4;
            let centre = if ring && placement.ring_ground == RingGround::Centre {
                ground(placement.position)
            } else {
                None
            };
            let textures =
                self.materials
                    .get(part.material)
                    .map_or_else(MaterialViews::default, |textures| {
                        let mut clock = MaterialClock::default();
                        clock.advance(age, textures);
                        textures.views(&clock)
                    });
            for (cpu, primitive) in cpu.primitives.iter().zip(&gpu_mesh.primitives) {
                let draw = primitive.draw();
                let range = draw.indices.map_or(DrawRange::Vertices(draw.vertices), |index| {
                    DrawRange::Indices(IndexDraw {
                        buffer: index.buffer.slice(..),
                        format: index.format,
                        range: index.range,
                        base_vertex: 0,
                    })
                });
                let mut prepared = Part {
                    vertices: draw.vertex_buffer,
                    ring: None,
                    range,
                    material,
                    textures: textures.clone(),
                    model,
                    position: model.transform_point3(cpu.bounds.center().into()),
                };
                if ring {
                    let bytes = (cpu.positions.len() * MeshVertexLayout::STRIDE) as u64;
                    let max = gpu.device().limits().max_buffer_size;
                    if bytes > max {
                        return Err(MeshLoadError::BufferSize { bytes, max }.into());
                    }
                    let mut cpu = cpu.clone();
                    for position in &mut cpu.positions {
                        let local = local_model.transform_point3(Vec3::from(*position));
                        *position = placement.ring_vertex(local, centre, &ground).to_array();
                    }
                    let vertices = pack_vertices(&cpu, self.colour_pipeline);
                    prepared.ring = Some(gpu.device().create_buffer_init(
                        &wgpu::util::BufferInitDescriptor {
                            label: Some("target ground ring"),
                            contents: &vertices,
                            usage: wgpu::BufferUsages::VERTEX,
                        },
                    ));
                    prepared.model = Mat4::IDENTITY;
                }
                result.parts.push(prepared);
            }
        }
        Ok(result)
    }
}

/// Each part's world model and its model in the shape's own space, in [`ShapeAsset::parts`] order. The world model
/// poses the parts under the marker's placement (scale and translation, HUD-059) as any placed shape's are, so a
/// `face_camera_y` part turns to the camera about its world pivot (MESH-042). The ground ring (HUD-060) places its
/// vertices from the shape-space model.
fn part_models(
    shape: &ShapeAsset,
    placement: Placement,
    age: Duration,
    camera: Vec3,
) -> Result<Vec<(Mat4, Mat4)>, MarkerError> {
    let time = age.as_secs_f64();
    let placed = Transform {
        translation: placement.position.to_array(),
        scale: placement.scale.to_array(),
        ..Transform::default()
    };
    let world = shape.evaluate(time, placed, camera.to_array(), |_| 0.0)?;
    let local = shape.evaluate(
        time,
        Transform::default(),
        (camera - placement.position).to_array(),
        |_| 0.0,
    )?;
    let model =
        |matrix: cs_formats::shape::Matrix| glam::DMat4::from_cols_array_2d(&matrix.columns()).as_mat4();
    Ok(world
        .parts()
        .iter()
        .zip(local.parts())
        .map(|(world, local)| (model(world.matrix), model(local.matrix)))
        .collect())
}

#[derive(Debug)]
pub struct PreparedMarker<'a> {
    parts: Vec<Part<'a>>,
}

#[derive(Debug)]
struct Part<'a> {
    vertices: &'a wgpu::Buffer,
    ring: Option<wgpu::Buffer>,
    range: DrawRange<'a>,
    material: &'a Material,
    textures: MaterialViews,
    model: Mat4,
    position: Vec3,
}

impl PreparedMarker<'_> {
    pub fn submit<'a>(&'a self, frame: &mut ClassicFrame<'a>) -> Result<(), RenderError> {
        self.submit_ordered(frame, false)
    }

    pub fn submit_ordered<'a>(
        &'a self,
        frame: &mut ClassicFrame<'a>,
        after_characters: bool,
    ) -> Result<(), RenderError> {
        for part in &self.parts {
            frame.submit_target_marker(
                Draw {
                    vertices: part.ring.as_ref().unwrap_or(part.vertices).slice(..),
                    range: part.range.clone(),
                    material: part.material,
                    textures: &part.textures,
                    model: part.model,
                    sort_position: part.position,
                    lights: &[],
                    kind: DrawKind::WorldUi,
                },
                after_characters,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use cs_formats::{
        gltf::{self, AccessorData, AccessorSpec, CS_MATERIAL, CS_PART, CS_SHAPE, ElementType, GlbBuilder},
        mesh::ColourOp,
        shape::{FaceAxis, PartBehavior, ShapeRoot},
    };

    use super::*;

    #[test]
    fn t_hud_06_marker_scale_and_q342_ground_samples() {
        let position = Vec3::new(4.0, 5.0, 6.0);
        let class = MarkerClass {
            width: 2.0,
            height: 1.5,
            lift: 0.2,
            ring_ground: RingGround::Vertex,
        };
        let marker = Placement::character(position, 0.6, 2.0, class);
        assert_eq!(marker.scale, Vec3::new(1.2, 3.0, 1.2));
        assert_eq!(
            Placement::object(position, Vec3::new(3.0, 2.0, 4.0)).scale,
            Vec3::new(5.0, 2.0, 5.0)
        );
        let ground = |point: Vec3| Some(point.x * 0.25 + point.z * 0.5);
        let centre_height = ground(position);
        let centre_marker = Placement {
            ring_ground: RingGround::Centre,
            ..marker
        };
        for [x, z] in [[1.0, 1.0], [-1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]] {
            let local = Vec3::new(x, 0.0, z);
            let vertex = marker.ring_vertex(local, None, &ground);
            let expected = (4.0 + x * 3.0) * 0.25 + (6.0 + z * 3.0) * 0.5 + 0.2;
            assert!((vertex.y - expected).abs() < 1e-4);
            assert_eq!([vertex.x, vertex.z], [4.0 + x * 1.2, 6.0 + z * 1.2]);
            assert!((centre_marker.ring_vertex(local, centre_height, &ground).y - 4.2).abs() < 1e-4);
        }
        let edge = |point: Vec3| (point.x <= 6.0).then(|| ground(point)).flatten();
        let outside = Vec3::new(1.0, 2.0, 1.0);
        assert!((marker.ring_vertex(outside, None, &edge).y - 5.2).abs() < 1e-4);
        assert!((centre_marker.ring_vertex(outside, None, &edge).y - 5.2).abs() < 1e-4);
    }

    /// A synthetic marker of two parts, each a quad in its local xy plane with one material: part 0 at `pivot` with
    /// `behavior` and `face_axis`, part 1 a plain part at the origin, under a root turned by `root_rotation`.
    struct TestShape {
        pivot: [f32; 3],
        behavior: PartBehavior,
        face_axis: FaceAxis,
        root_rotation: [f32; 4],
        normal: Option<[f32; 3]>,
        normal_scale: Option<f32>,
        material: Material,
    }

    impl TestShape {
        fn new(pivot: [f32; 3], behavior: PartBehavior, lit: bool) -> Self {
            let mut material = Material::default();
            material.lit = lit;
            material.two_sided = true;
            material.colour_op = ColourOp::Diffuse;
            Self {
                pivot,
                behavior,
                face_axis: FaceAxis::PlusZ,
                root_rotation: [0.0, 0.0, 0.0, 1.0],
                normal: None,
                normal_scale: None,
                material,
            }
        }

        fn glb(&self) -> Vec<u8> {
            let mut builder = GlbBuilder::new();
            let mut vertex = |data, kind| {
                builder
                    .add_accessor(AccessorSpec::new(data, kind).vertex())
                    .unwrap()
            };
            let mut attributes = std::collections::BTreeMap::new();
            if let Some(normal) = self.normal {
                attributes.insert(
                    "NORMAL".into(),
                    vertex(AccessorData::F32(normal.repeat(4)), ElementType::Vec3),
                );
            }
            if let Some(scale) = self.normal_scale {
                attributes.insert(
                    cs_formats::mesh::CS_NORMAL_SCALE.into(),
                    vertex(AccessorData::F32(vec![scale; 4]), ElementType::Scalar),
                );
            }
            let positions = builder
                .add_accessor(
                    AccessorSpec::new(
                        AccessorData::F32(
                            [
                                [-1.0, -1.0, 0.0],
                                [1.0, -1.0, 0.0],
                                [-1.0, 1.0, 0.0],
                                [1.0, 1.0, 0.0],
                            ]
                            .concat(),
                        ),
                        ElementType::Vec3,
                    )
                    .vertex()
                    .bounds(),
                )
                .unwrap();
            attributes.insert("POSITION".into(), positions);
            let indices = builder
                .add_accessor(
                    AccessorSpec::new(AccessorData::U16(vec![0, 1, 2, 2, 1, 3]), ElementType::Scalar).index(),
                )
                .unwrap();
            let mut primitive = gltf::Primitive::default();
            primitive.attributes = attributes;
            primitive.indices = Some(indices);
            primitive.material = Some(0);
            let mut mesh = gltf::Mesh::default();
            mesh.primitives = vec![primitive];
            let mut gltf_material = gltf::Material::default();
            gltf_material
                .extensions
                .insert(CS_MATERIAL.into(), self.material.to_json());
            let mut root = gltf::Node::default();
            root.children = vec![1, 2];
            root.rotation = Some(self.root_rotation);
            root.extensions
                .insert(CS_SHAPE.into(), ShapeRoot::default().to_json());
            let mut first = gltf::Node::default();
            first.mesh = Some(0);
            first.translation = Some(self.pivot);
            first.extensions.insert(
                CS_PART.into(),
                self.behavior.to_json_with_face_axis(self.face_axis),
            );
            let mut second = gltf::Node::default();
            second.mesh = Some(0);
            let mut scene = gltf::Scene::default();
            scene.nodes = vec![0];
            let doc = builder.document_mut();
            doc.meshes = vec![mesh];
            doc.materials = vec![gltf_material];
            doc.nodes = vec![root, first, second];
            doc.scenes = vec![scene];
            doc.scene = Some(0);
            builder.require_extension(CS_MATERIAL);
            cs_formats::shape::finish_glb(builder).unwrap()
        }
    }

    fn marker_shape(pivot: [f32; 3], behavior: PartBehavior, lit: bool) -> Vec<u8> {
        TestShape::new(pivot, behavior, lit).glb()
    }

    // HUD-059 with MESH-040 and MESH-042: under the marker's scale and translation, a `face_camera_y` part stays at
    // its pivot's world position (position + scale × pivot) and turns about world Y so its local +z points
    // horizontally at the camera, whatever the camera's yaw; its vertical axis keeps the marker's y scale. A plain
    // part does not turn. At yaw 0 the camera is exactly in line with the pivot on x, so the local +z points directly
    // away from the camera instead (Q-2038).
    #[test]
    fn t_hud_059_marker_part_faces_camera_y() {
        let facing = PartBehavior {
            face_camera_y: true,
            sway: None,
        };
        let pivot = Vec3::new(1.0, 0.5, -0.5);
        let shape = ShapeAsset::from_slice(&marker_shape(pivot.to_array(), facing, true)).unwrap();
        let placement = Placement {
            position: Vec3::new(10.0, 2.0, 5.0),
            scale: Vec3::new(2.0, 3.0, 2.0),
            lift: 0.1,
            ring_ground: RingGround::Vertex,
        };
        let world_pivot = placement.position + placement.scale * pivot;
        let plain = Mat4::from_translation(placement.position) * Mat4::from_scale(placement.scale);
        let close = |a: Vec3, b: Vec3| assert!(a.abs_diff_eq(b, 1e-4), "{a} != {b}");
        for yaw in [0.0_f32, 0.7, 2.5, -1.2, -3.0] {
            let toward = Vec3::new(yaw.sin(), 0.0, yaw.cos());
            let camera = world_pivot + toward * 4.0 + Vec3::Y * 6.0;
            let models = part_models(&shape, placement, Duration::ZERO, camera).unwrap();
            let (model, _) = models[0];
            close(model.transform_point3(Vec3::ZERO), world_pivot);
            let facing = if yaw == 0.0 { -toward } else { toward };
            close(model.transform_vector3(Vec3::Z).normalize(), facing);
            close(model.transform_vector3(Vec3::Y), Vec3::Y * placement.scale.y);
            assert!(models[1].0.abs_diff_eq(plain, 1e-5), "{}", models[1].0);
        }
    }

    /// Renders a marker built from `glb` on a 16 × 16 target under an identity view and projection (so world x and y
    /// are the screen's, and z 0..1 its depth), with the given scene ambient and lights, and returns pixel `at`'s
    /// colour. `eye` is the camera position the marker's parts face and the lighting's eye.
    #[cfg(feature = "gpu")]
    fn render(
        glb: Vec<u8>,
        placement: Placement,
        eye: Vec3,
        (ambient, lights, normalize_normals): (f32, &[crate::shading::Light], bool),
        at: [u32; 2],
    ) -> [u8; 3] {
        use std::convert::Infallible;

        use cs_platform::window::PixelSize;

        use crate::{
            MeshCache, MeshCacheConfig, OffscreenTarget, RenderOptions, TextureCacheConfig,
            material::MaterialDefaults,
            passes::{ClassicRenderer, PassSettings},
            shading::{Camera, LightingSettings, Scene},
        };

        let size = PixelSize::new(16, 16);
        let gpu = GpuDevice::headless().unwrap();
        let options = RenderOptions::default();
        let shape = ShapeAsset::from_slice(&glb).unwrap();
        let mut meshes = MeshCache::with_colour_pipeline(
            gpu.clone(),
            MeshCacheConfig::default(),
            options.color_pipeline,
            move |_| Ok::<_, Infallible>(glb.clone()),
        )
        .unwrap();
        let mesh = meshes.load("mesh/marker.glb".parse().unwrap());
        meshes.finish(&mesh, Duration::from_secs(30)).unwrap();
        let mut textures = TextureCache::new(gpu.clone(), TextureCacheConfig::default(), |_| {
            Ok::<_, Infallible>(Vec::new())
        })
        .unwrap();
        let marker = Marker::new(shape, mesh, &mut textures).unwrap();
        let mut renderer =
            ClassicRenderer::with_vertex_layout(&gpu, options, MeshVertexLayout::LAYOUT).unwrap();
        let target = renderer.create_target(size).unwrap();
        let mut output = OffscreenTarget::with_device(&gpu, size, options).unwrap();
        let mut lighting = LightingSettings::default();
        lighting.normalize_normals = normalize_normals;
        let scene = Scene {
            camera: Camera {
                eye,
                view: Mat4::IDENTITY,
                projection: Mat4::IDENTITY,
                far: 100.0,
            },
            ambient: [ambient; 3],
            fog: None,
            lighting,
        };
        let prepared = marker
            .prepare(&gpu, placement, usize::MAX, Duration::ZERO, eye, |_| None)
            .unwrap();
        let mut frame = renderer.begin_frame_with_lights(
            scene,
            MaterialDefaults::default(),
            PassSettings::default(),
            lights,
        );
        prepared.submit(&mut frame).unwrap();
        let prepared = target.prepare(frame, wgpu::Color::BLACK, |_, _| {}).unwrap();
        output
            .render(wgpu::Color::BLACK, |pass| prepared.present(pass))
            .unwrap();
        let image = output.read_back().unwrap();
        let [x, y] = at;
        let at = ((y * size.width + x) * 4) as usize;
        [image.rgba[at], image.rgba[at + 1], image.rgba[at + 2]]
    }

    #[cfg(feature = "gpu")]
    fn sun(direction: Vec3, diffuse: f32) -> crate::shading::Light {
        crate::shading::Light {
            kind: crate::shading::LightKind::Directional { direction },
            diffuse: [diffuse; 3],
            ambient: [0.0; 3],
            specular: [0.0; 3],
        }
    }

    #[cfg(feature = "gpu")]
    fn near(colour: [u8; 3], expected: f32) {
        let expected = (expected * 255.0).round() as u8;
        assert!(
            colour.iter().all(|value| value.abs_diff(expected) <= 1),
            "{colour:?} != {expected}"
        );
    }

    // HUD-059 with MESH-020: the marker's parts are drawn as any shape part is. A `lit` part takes the frame's scene
    // lights and ambient, so its colour follows them; an unlit part's lit colour is white whatever they are.
    #[cfg(feature = "gpu")]
    #[test]
    fn t_hud_059_marker_lit_part_takes_scene_lights() {
        let placement = Placement {
            position: Vec3::new(0.0, 0.0, 0.5),
            scale: Vec3::splat(0.5),
            lift: 0.0,
            ring_ground: RingGround::Vertex,
        };
        for lit in [true, false] {
            let centre = |ambient, diffuse| {
                render(
                    marker_shape([0.0; 3], PartBehavior::default(), lit),
                    placement,
                    Vec3::new(0.0, 0.0, -1.0),
                    // The quad faces the light, which travels along -z.
                    (ambient, &[sun(Vec3::NEG_Z, diffuse)], true),
                    [8, 8],
                )
            };
            let base = centre(0.1, 0.2);
            let brighter_light = centre(0.1, 0.5);
            let brighter_ambient = centre(0.4, 0.2);
            if lit {
                // Material ambient and diffuse are white and the light hits the quad head on: ambient + diffuse.
                near(base, 0.3);
                near(brighter_light, 0.6);
                near(brighter_ambient, 0.6);
            } else {
                assert_eq!(base, [255; 3]);
                assert_eq!(brighter_light, base);
                assert_eq!(brighter_ambient, base);
            }
        }
    }

    /// The structure of a converted marker: a root turned 180° about y; part 0 a camera-facing quad (`minus_z`) whose
    /// normal is its face axis, above the origin; an additive (one, one) lit material with ambient 0.5 and no
    /// diffuse, emissive or specular set.
    fn converted_marker(normal: [f32; 3]) -> TestShape {
        let mut shape = TestShape::new(
            [0.0, 1.0908, 0.0],
            PartBehavior {
                face_camera_y: true,
                sway: None,
            },
            true,
        );
        shape.face_axis = FaceAxis::MinusZ;
        shape.root_rotation = [0.0, 1.0, 0.0, 0.0];
        shape.normal = Some(normal);
        shape.normal_scale = Some(1.0);
        let mut material = Material::default();
        material.ambient = [0.5; 4];
        material.blend = cs_formats::mesh::Blend::Factors {
            src: cs_formats::mesh::BlendFactor::One,
            dst: cs_formats::mesh::BlendFactor::One,
        };
        material.depth_write = false;
        material.two_sided = true;
        shape.material = material;
        shape
    }

    // HUD-059 with MESH-042 and REN-021: a `minus_z` camera-facing part under a root turned 180° turns its local -z,
    // and with it a -z normal, horizontally toward the camera, whichever side the camera is on. At yaw 0 the camera
    // is exactly in line with the pivot on x, so the normal points directly away from the camera instead (Q-2038).
    #[test]
    fn t_hud_059_marker_minus_z_part_normal_faces_camera() {
        let shape = ShapeAsset::from_slice(&converted_marker([0.0, 0.0, -1.0]).glb()).unwrap();
        let placement = Placement {
            position: Vec3::new(3.0, 1.0, -2.0),
            scale: Vec3::new(0.8, 2.3, 0.8),
            lift: 0.1,
            ring_ground: RingGround::Vertex,
        };
        for yaw in [0.0_f32, 0.7, 2.5, -1.2, -3.0] {
            let toward = Vec3::new(yaw.sin(), 0.0, yaw.cos());
            let camera = placement.position + toward * 6.0 + Vec3::Y * 4.0;
            let (model, _) = part_models(&shape, placement, Duration::ZERO, camera).unwrap()[0];
            let normal = crate::shading::normal_matrix(model)
                .transform_vector3(Vec3::NEG_Z)
                .normalize();
            let facing = if yaw == 0.0 { -toward } else { toward };
            assert!(normal.abs_diff_eq(facing, 1e-4), "{normal} != {facing}");
        }
    }

    // HUD-059 with MESH-020, MESH-042 and REN-022: the converted marker's camera-facing part, lit by a sun from above
    // and behind it and seen from in front, gets no diffuse light: its lit colour is its ambient term, material
    // ambient 0.5 × scene ambient, with normals renormalised or not.
    #[cfg(feature = "gpu")]
    #[test]
    fn t_hud_059_marker_facing_part_lit_from_behind_takes_ambient() {
        let placement = Placement {
            position: Vec3::new(0.0, 0.0, 0.5),
            scale: Vec3::splat(0.3),
            lift: 0.0,
            ring_ground: RingGround::Vertex,
        };
        // Part 0 spans y 0.03 to 0.63 around its pivot (0, 0.327, 0.5); pixel (8, 5) is at y 0.31 on screen. The
        // camera stands on either side of the part, with the sun above and behind the part as seen from it. The eye
        // is 0.01 off the pivot's line on x: exactly in line, the part would face away from it (MESH-042, Q-2038).
        for side in [-1.0, 1.0] {
            let eye = Vec3::new(0.01, 0.327, 5.0 * side);
            let behind_above = sun(Vec3::new(0.0, -1.0, side).normalize(), 1.0);
            for normalize in [true, false] {
                let colour = render(
                    converted_marker([0.0, 0.0, -1.0]).glb(),
                    placement,
                    eye,
                    (0.4, &[behind_above], normalize),
                    [8, 5],
                );
                near(colour, 0.5 * 0.4);
            }
        }
    }
}
