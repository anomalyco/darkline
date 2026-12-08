//! The GPU copy of one `reader-3d` scene.
//!
//! Everything here belongs to one device and dies with it: buffers, the lazy
//! textures and the two uniform bind groups. Nothing holds a `Device`, a `Queue`
//! or a surface, so a lost device frees all of it by dropping the `GpuScene`.

use std::collections::HashSet;

use reader_3d::{Mat4, Scene, Topology, Vec3, Viewer3D};
use wgpu::util::DeviceExt;

use crate::uniforms::{DRAW_SIZE, DRAW_STRIDE, FRAME_SIZE, FrameUniforms};

/// The scene's largest texture is clamped to this and to the device's own limit
/// (WebGL2 guarantees 2048). A texture past the limit is skipped, not resampled, so
/// it cannot stall an activation; the material still draws with its diffuse colour.
const TEXTURE_CAP: u32 = 4096;

/// 12 edges of the unit cube: the edge list (24 indices) and its 12 triangles (36).
pub(crate) const BOX_EDGE_COUNT: u32 = 24;
pub(crate) const BOX_FACE_COUNT: u32 = 36;

/// One node's place in the shared buffers: its bounding box and its slices of the
/// per-node edge and crease lists.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NodeInfo {
    /// Unit cube to the node's object-space AABB.
    pub box_model: Mat4,
    /// First index in the edge buffer.
    pub edge_first: u32,
    /// Indices (two per edge).
    pub edge_count: u32,
    /// First index in the crease buffer.
    pub crease_first: u32,
    /// Indices (two per crease).
    pub crease_count: u32,
}

/// One texture's state: decoded once, or failed once and not retried.
pub(crate) enum TextureSlot {
    /// Not decoded yet.
    Missing,
    /// Decoding or the size check failed; the material draws its diffuse colour.
    Failed,
    /// Uploaded. The bind group holds the texture view (and through it the texture),
    /// so dropping the `Texture` handle here keeps the pixels alive and frees them
    /// when the scene does.
    Ready {
        /// Group 2 for every draw that uses it.
        bind: wgpu::BindGroup,
    },
}

/// One scene's buffers and lazy textures.
pub struct GpuScene {
    pub(crate) vertices: wgpu::Buffer,
    pub(crate) triangles: wgpu::Buffer,
    pub(crate) lines: wgpu::Buffer,
    pub(crate) points: wgpu::Buffer,
    /// Per-node edge lists (the scene's edge list split by node, so each node's own
    /// model matrix applies).
    pub(crate) edges: wgpu::Buffer,
    /// Per-node crease lists, for the outline modes.
    pub(crate) creases: wgpu::Buffer,
    pub(crate) box_vertices: wgpu::Buffer,
    pub(crate) box_edges: wgpu::Buffer,
    pub(crate) box_faces: wgpu::Buffer,
    pub(crate) triangle_count: u32,
    pub(crate) line_count: u32,
    pub(crate) point_count: u32,
    pub(crate) edge_count: u32,
    pub(crate) crease_count: u32,
    pub(crate) nodes: Vec<NodeInfo>,
    pub(crate) frame: wgpu::Buffer,
    pub(crate) frame_bind: wgpu::BindGroup,
    pub(crate) draws: wgpu::Buffer,
    pub(crate) draw_bind: wgpu::BindGroup,
    draw_slots: u32,
    pub(crate) textures: Vec<TextureSlot>,
    bytes: usize,
}

impl GpuScene {
    /// Upload `scene`. Buffers are written once; textures wait for their first draw.
    pub(crate) fn upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        frame_layout: &wgpu::BindGroupLayout,
        draw_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let vertices = vertex_buffer(device, "render-3d vertices", &scene.vertices);
        let triangles = index_buffer(device, "render-3d triangles", &scene.triangle_indices);
        let lines = index_buffer(device, "render-3d lines", &scene.line_indices);
        let points = index_buffer(device, "render-3d points", &scene.point_indices);
        let (box_vertices, box_edges, box_faces) = box_geometry(device);
        let (edges, creases, nodes) = node_slices(scene);
        let edges = index_buffer(device, "render-3d edges", &edges);
        let creases = index_buffer(device, "render-3d creases", &creases);

        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("render-3d frame"),
            size: FRAME_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&frame, 0, bytemuck::bytes_of(&FrameUniforms::default()));
        let frame_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("render-3d frame"),
            layout: frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame.as_entire_binding(),
            }],
        });
        let (draws, draw_bind, draw_slots) = draws_buffer(device, draw_layout, 64);

        let mut gpu = Self {
            vertices,
            triangles,
            lines,
            points,
            edges,
            creases,
            box_vertices,
            box_edges,
            box_faces,
            triangle_count: scene.triangle_indices.len() as u32,
            line_count: scene.line_indices.len() as u32,
            point_count: scene.point_indices.len() as u32,
            edge_count: scene.edge_indices.len() as u32,
            crease_count: scene.crease_indices.len() as u32,
            nodes,
            frame,
            frame_bind,
            draws,
            draw_bind,
            draw_slots,
            textures: (0..scene.textures.len())
                .map(|_| TextureSlot::Missing)
                .collect(),
            bytes: 0,
        };
        gpu.bytes = gpu.buffer_bytes();
        gpu
    }

    /// The exact GPU bytes this scene holds: buffers and uploaded textures.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Nodes in the scene (one model matrix each).
    pub fn nodes(&self) -> usize {
        self.nodes.len()
    }

    /// Triangle indices uploaded.
    pub fn triangles(&self) -> u32 {
        self.triangle_count
    }

    /// Line indices uploaded.
    pub fn lines(&self) -> u32 {
        self.line_count
    }

    /// Point indices uploaded.
    pub fn points(&self) -> u32 {
        self.point_count
    }

    /// Edge indices uploaded (every node's share).
    pub fn edges(&self) -> u32 {
        self.edge_count
    }

    /// Crease (silhouette) indices uploaded (every node's share).
    pub fn creases(&self) -> u32 {
        self.crease_count
    }

    /// Textures uploaded so far.
    pub fn textures(&self) -> usize {
        self.textures
            .iter()
            .filter(|slot| matches!(slot, TextureSlot::Ready { .. }))
            .count()
    }

    /// Grow the draw-uniform buffer to `slots`, if it is smaller. One buffer serves
    /// every draw of the frame with dynamic offsets.
    pub(crate) fn ensure_draws(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        slots: u32,
    ) {
        if slots <= self.draw_slots {
            return;
        }
        let slots = slots.max(self.draw_slots * 2).max(64);
        self.bytes += (slots - self.draw_slots) as usize * DRAW_STRIDE as usize;
        let (buffer, bind, _) = draws_buffer(device, layout, slots);
        self.draws = buffer;
        self.draw_bind = bind;
        self.draw_slots = slots;
    }

    /// Decode and upload texture `index` if it is needed and not failed; a failure is
    /// remembered so a broken image is decoded once, not every frame.
    pub(crate) fn ensure_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewer: &mut Viewer3D,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        index: u32,
    ) {
        let index = index as usize;
        match self.textures.get(index) {
            Some(TextureSlot::Missing) => {}
            _ => return,
        }
        viewer.decode_texture(index as u32);
        let max = device.limits().max_texture_dimension_2d.min(TEXTURE_CAP);
        let uploaded = viewer.texture_image(index as u32).and_then(|image| {
            if image.width == 0 || image.height == 0 || image.width > max || image.height > max {
                return None;
            }
            let size = wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            };
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("render-3d diffuse"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // sRGB: the shader works in linear light and encodes on the way out.
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &image.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(image.width * 4),
                    rows_per_image: Some(image.height),
                },
                size,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("render-3d diffuse"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            });
            let bytes = (u64::from(image.width) * u64::from(image.height) * 4) as usize;
            Some((bind, bytes))
        });
        match uploaded {
            Some((bind, bytes)) => {
                self.textures[index] = TextureSlot::Ready { bind };
                self.bytes += bytes;
            }
            None => self.textures[index] = TextureSlot::Failed,
        }
    }

    /// The bind group for a material's texture, if it uploaded.
    pub(crate) fn texture_bind(&self, index: Option<u32>) -> Option<&wgpu::BindGroup> {
        match self.textures.get(index? as usize)? {
            TextureSlot::Ready { bind, .. } => Some(bind),
            _ => None,
        }
    }

    fn buffer_bytes(&self) -> usize {
        [
            &self.vertices,
            &self.triangles,
            &self.lines,
            &self.points,
            &self.edges,
            &self.creases,
            &self.box_vertices,
            &self.box_edges,
            &self.box_faces,
            &self.frame,
            &self.draws,
        ]
        .into_iter()
        .map(|buffer| buffer.size() as usize)
        .sum()
    }
}

fn vertex_buffer(device: &wgpu::Device, label: &str, data: &[reader_3d::Vertex3D]) -> wgpu::Buffer {
    if data.is_empty() {
        return device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: 36,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
    }
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
    })
}

fn index_buffer(device: &wgpu::Device, label: &str, data: &[u32]) -> wgpu::Buffer {
    if data.is_empty() {
        return device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: 4,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
    })
}

fn draws_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    slots: u32,
) -> (wgpu::Buffer, wgpu::BindGroup, u32) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("render-3d draws"),
        size: u64::from(slots) * DRAW_STRIDE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("render-3d draws"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: wgpu::BufferSize::new(DRAW_SIZE as u64),
            }),
        }],
    });
    (buffer, bind, slots)
}

/// The unit cube the bounding-box modes draw: eight corners, twelve edges and twelve
/// triangles. Its normals are never read (box faces are flat `/FC` colour).
fn box_geometry(device: &wgpu::Device) -> (wgpu::Buffer, wgpu::Buffer, wgpu::Buffer) {
    let mut corners = Vec::with_capacity(8);
    for z in 0..2 {
        for y in 0..2 {
            for x in 0..2 {
                corners.push(reader_3d::Vertex3D {
                    pos: [x as f32, y as f32, z as f32],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                    color: [255, 255, 255, 255],
                });
            }
        }
    }
    // Corner index is x + 2y + 4z.
    let edges: [u32; BOX_EDGE_COUNT as usize] = [
        0, 1, 1, 3, 3, 2, 2, 0, 4, 5, 5, 7, 7, 6, 6, 4, 0, 4, 1, 5, 2, 6, 3, 7,
    ];
    let faces: [u32; BOX_FACE_COUNT as usize] = [
        0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4,
        1, 5, 7, 1, 7, 3,
    ];
    (
        vertex_buffer(device, "render-3d box", &corners),
        index_buffer(device, "render-3d box edges", &edges),
        index_buffer(device, "render-3d box faces", &faces),
    )
}

/// Per-node edge and crease lists plus each node's bounding box.
///
/// The scene's own edge lists are welded by position across the whole scene, which is
/// right for one node and wrong for several: an edge's endpoints live in its node's
/// object space and every node has its own model matrix. So one node's scene uses the
/// lists as they are (no copy, no hashing), and a scene with several nodes splits them
/// with one pass over the triangles.
fn node_slices(scene: &Scene) -> (Vec<u32>, Vec<u32>, Vec<NodeInfo>) {
    let mut nodes: Vec<NodeInfo> = Vec::with_capacity(scene.nodes.len());
    let mut boxes = Vec::with_capacity(scene.nodes.len());
    let mut geometry = 0u32;
    for node in &scene.nodes {
        let (model, any) = node_box(scene, node);
        if any
            && node.parts.iter().any(|&p| {
                scene
                    .parts
                    .get(p as usize)
                    .is_some_and(|part| part.topology == Topology::Triangles)
            })
        {
            geometry += 1;
        }
        boxes.push(model);
    }

    let mut edges = Vec::new();
    let mut creases = Vec::new();
    if geometry <= 1 {
        edges.extend_from_slice(&scene.edge_indices);
        creases.extend_from_slice(&scene.crease_indices);
        let (edge_count, crease_count) = (edges.len() as u32, creases.len() as u32);
        let first = scene
            .nodes
            .iter()
            .position(|node| {
                node.parts.iter().any(|&p| {
                    scene
                        .parts
                        .get(p as usize)
                        .is_some_and(|part| part.topology == Topology::Triangles)
                })
            })
            .unwrap_or(0);
        for (i, model) in boxes.into_iter().enumerate() {
            let owner = i == first;
            nodes.push(NodeInfo {
                box_model: model,
                edge_first: 0,
                edge_count: if owner { edge_count } else { 0 },
                crease_first: 0,
                crease_count: if owner { crease_count } else { 0 },
            });
        }
        return (edges, creases, nodes);
    }

    // Weld by position, as reader-3d's own edge builder does: the vertex buffer
    // repeats a corner per face for flat normals, but a wireframe shares the edge.
    let keys: Vec<[u32; 3]> = scene
        .vertices
        .iter()
        .map(|v| [v.pos[0].to_bits(), v.pos[1].to_bits(), v.pos[2].to_bits()])
        .collect();
    let crease_of: HashSet<([u32; 3], [u32; 3])> = scene
        .crease_indices
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| key_of(&keys, pair[0], pair[1]))
        .collect();

    for (i, node) in scene.nodes.iter().enumerate() {
        let edge_first = edges.len() as u32;
        let crease_first = creases.len() as u32;
        let mut seen: HashSet<([u32; 3], [u32; 3])> = HashSet::new();
        for &part_index in &node.parts {
            let Some(part) = scene.parts.get(part_index as usize) else {
                continue;
            };
            if part.topology != Topology::Triangles {
                continue;
            }
            let start = part.first_index as usize;
            let end = start
                .saturating_add(part.index_count as usize)
                .min(scene.triangle_indices.len());
            for tri in scene.triangle_indices[start..end].as_chunks::<3>().0 {
                for corner in 0..3 {
                    let (a, b) = (tri[corner], tri[(corner + 1) % 3]);
                    let key = key_of(&keys, a, b);
                    if !seen.insert(key) {
                        continue;
                    }
                    edges.push(a);
                    edges.push(b);
                    if crease_of.contains(&key) {
                        creases.push(a);
                        creases.push(b);
                    }
                }
            }
        }
        nodes.push(NodeInfo {
            box_model: boxes[i],
            edge_first,
            edge_count: edges.len() as u32 - edge_first,
            crease_first,
            crease_count: creases.len() as u32 - crease_first,
        });
    }
    (edges, creases, nodes)
}

fn key_of(keys: &[[u32; 3]], a: u32, b: u32) -> ([u32; 3], [u32; 3]) {
    let ka = keys.get(a as usize).copied().unwrap_or([0; 3]);
    let kb = keys.get(b as usize).copied().unwrap_or([0; 3]);
    if ka <= kb { (ka, kb) } else { (kb, ka) }
}

/// A node's object-space AABB as a unit-cube transform, and whether it had geometry.
fn node_box(scene: &Scene, node: &reader_3d::Node) -> (Mat4, bool) {
    let mut low = Vec3::new(f64::MAX, f64::MAX, f64::MAX);
    let mut high = Vec3::new(f64::MIN, f64::MIN, f64::MIN);
    let mut any = false;
    for &part_index in &node.parts {
        let Some(part) = scene.parts.get(part_index as usize) else {
            continue;
        };
        let indices = match part.topology {
            Topology::Triangles => &scene.triangle_indices,
            Topology::Lines => &scene.line_indices,
            Topology::Points => &scene.point_indices,
        };
        let start = part.first_index as usize;
        let end = start
            .saturating_add(part.index_count as usize)
            .min(indices.len());
        for &i in &indices[start..end] {
            if let Some(vertex) = scene.vertices.get(i as usize) {
                let point = Vec3::new(
                    f64::from(vertex.pos[0]),
                    f64::from(vertex.pos[1]),
                    f64::from(vertex.pos[2]),
                );
                low = low.min(point);
                high = high.max(point);
                any = true;
            }
        }
    }
    if !any {
        return (Mat4::scale(Vec3::ZERO), false);
    }
    (Mat4::translation(low).mul(&Mat4::scale(high - low)), true)
}
