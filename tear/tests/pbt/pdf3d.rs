//! Adversarial property and fuzz suites for the 3D PDF decoders (`reader-3d`).
//!
//! Every byte stream a PDF can carry is attacker-controlled: a `U3D\0` or `PRC` payload is
//! fuzzed raw, wrapped in the format magic, grammar-mutated from a real cube and triangle, and
//! pushed through the arithmetic-coded and PRC sub-parsers under `Limits::TEST`. A malformed
//! stream must be an `Err`, never a panic, out-of-bounds read, overflow or leaked `Scene`.
//!
//! Whenever a stream does decode, the scene is checked structurally and geometrically (finite
//! positions, normals and bounds, every index in range, part ranges inside their buffers),
//! decoded a second time (determinism) and rasterised (`Viewer3D` + `rasterize_rgba`), so an
//! accepted stream cannot smuggle in a broken scene.

use std::sync::{Arc, Mutex, MutexGuard};

use reader_3d::prc::bitstream::PrcBitReader;
use reader_3d::prc::{container, tess};
use reader_3d::u3d::bitstream::{ArithmeticDecoder, Context};
use reader_3d::u3d::blocks::parse_file_header;
use reader_3d::{
    Budget, Limits, Scene, Topology, Viewer3D, decode, decode_prc, decode_u3d, live_scenes,
    rasterize_rgba,
};
use tear_pbt::prelude::*;

// `live_scenes()` is process-global, and properties run on parallel threads. Every property that
// decodes holds this lock from baseline to drop so a scene another test is still holding can
// never look like a leak.
static LIVE_LOCK: Mutex<()> = Mutex::new(());

fn live_guard() -> MutexGuard<'static, ()> {
    LIVE_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Scene invariants
// ---------------------------------------------------------------------------------------------

fn index_in_range(name: &str, indices: &[u32], vertices: usize) {
    for &index in indices {
        prop_assert!(
            (index as usize) < vertices,
            "{name} index {index} is outside the {vertices}-vertex buffer"
        );
    }
}

/// Everything an accepted scene must satisfy, independent of the format that produced it.
fn assert_scene_invariants(scene: &Scene) {
    let vertices = scene.vertices.len();
    for (i, vertex) in scene.vertices.iter().enumerate() {
        prop_assert!(
            vertex.pos.iter().all(|v| v.is_finite()),
            "vertex {i} has a non-finite position {:?}",
            vertex.pos
        );
        prop_assert!(
            vertex.normal.iter().all(|v| v.is_finite()),
            "vertex {i} has a non-finite normal {:?}",
            vertex.normal
        );
        prop_assert!(
            vertex.uv.iter().all(|v| v.is_finite()),
            "vertex {i} has a non-finite uv {:?}",
            vertex.uv
        );
    }

    index_in_range("triangle", &scene.triangle_indices, vertices);
    index_in_range("edge", &scene.edge_indices, vertices);
    index_in_range("crease", &scene.crease_indices, vertices);
    index_in_range("line", &scene.line_indices, vertices);
    index_in_range("point", &scene.point_indices, vertices);
    prop_assert_eq!(scene.triangle_indices.len() % 3, 0, "triangle list is not triangular");
    prop_assert_eq!(scene.edge_indices.len() % 2, 0, "edge list is not paired");
    prop_assert_eq!(scene.crease_indices.len() % 2, 0, "crease list is not paired");
    prop_assert_eq!(scene.line_indices.len() % 2, 0, "line list is not paired");

    for (i, part) in scene.parts.iter().enumerate() {
        let (name, buffer, stride) = match part.topology {
            Topology::Triangles => ("triangle", &scene.triangle_indices, 3),
            Topology::Lines => ("line", &scene.line_indices, 2),
            Topology::Points => ("point", &scene.point_indices, 1),
        };
        prop_assert_eq!(
            (part.index_count as usize) % stride,
            0,
            "part {i} ({name}) index count {} is not a multiple of {stride}",
            part.index_count
        );
        let start = part.first_index as usize;
        let end = start
            .checked_add(part.index_count as usize)
            .expect("part range overflows usize");
        prop_assert!(
            end <= buffer.len(),
            "part {i} ({name}) range {start}..{end} is outside its {}-index buffer",
            buffer.len()
        );
        for &index in &buffer[start..end] {
            let adjusted = i64::from(index) - i64::from(part.base_vertex);
            prop_assert!(
                adjusted >= 0 && (adjusted as usize) < vertices,
                "part {i} ({name}) index {index} with base {} is outside the {vertices}-vertex buffer",
                part.base_vertex
            );
        }
        prop_assert!(
            (part.node as usize) < scene.nodes.len(),
            "part {i} refers to node {} of {}",
            part.node,
            scene.nodes.len()
        );
        if let Some(material) = part.material {
            prop_assert!(
                (material as usize) < scene.materials.len(),
                "part {i} refers to material {material} of {}",
                scene.materials.len()
            );
        }
    }

    for (i, node) in scene.nodes.iter().enumerate() {
        prop_assert!(
            node.parent.is_none_or(|parent| (parent as usize) < i),
            "node {i} has parent {:?}, which is not before it",
            node.parent
        );
        for &part in &node.parts {
            prop_assert!(
                (part as usize) < scene.parts.len(),
                "node {i} refers to part {part} of {}",
                scene.parts.len()
            );
        }
        prop_assert!(node.local.is_finite(), "node {i} has a non-finite local transform");
        prop_assert!(node.world.is_finite(), "node {i} has a non-finite world transform");
        prop_assert!(
            node.normal_matrix.is_finite(),
            "node {i} has a non-finite normal matrix"
        );
        prop_assert!(
            node.opacity.is_finite() && (0.0..=1.0).contains(&node.opacity),
            "node {i} has opacity {}",
            node.opacity
        );
    }

    for (i, material) in scene.materials.iter().enumerate() {
        for value in material
            .diffuse
            .iter()
            .chain(material.ambient.iter())
            .chain(material.specular.iter())
            .chain(material.emissive.iter())
            .copied()
            .chain([material.shininess, material.opacity])
        {
            prop_assert!(value.is_finite(), "material {i} has a non-finite channel {value}");
        }
        if let Some(texture) = material.texture {
            prop_assert!(
                (texture as usize) < scene.textures.len(),
                "material {i} refers to texture {texture} of {}",
                scene.textures.len()
            );
        }
    }

    let bounds = scene.bounds;
    prop_assert!(bounds.min.is_finite(), "bounds.min is not finite: {:?}", bounds.min);
    prop_assert!(bounds.max.is_finite(), "bounds.max is not finite: {:?}", bounds.max);
    prop_assert!(
        bounds.center.is_finite(),
        "bounds.center is not finite: {:?}",
        bounds.center
    );
    prop_assert!(
        bounds.radius.is_finite() && bounds.radius >= 0.0,
        "bounds.radius is {}",
        bounds.radius
    );
    prop_assert!(
        bounds.origin_offset.is_finite(),
        "bounds.origin_offset is not finite: {:?}",
        bounds.origin_offset
    );
    if !scene.vertices.is_empty() && bounds.radius > 0.0 {
        prop_assert!(
            bounds.min.x <= bounds.max.x
                && bounds.min.y <= bounds.max.y
                && bounds.min.z <= bounds.max.z,
            "bounds min {:?} is not <= max {:?}",
            bounds.min,
            bounds.max
        );
    }
    prop_assert!(
        scene.units.is_finite() && scene.units > 0.0,
        "units is {}",
        scene.units
    );
}

/// The same bytes decoded again must produce the same scene (counts, geometry and bounds).
fn assert_deterministic(bytes: &[u8], first: &Scene) {
    let second = match decode(bytes, &Limits::TEST, None) {
        Ok(scene) => scene,
        Err(error) => {
            prop_assert!(false, "second decode of the same bytes failed: {error:?}");
            return;
        }
    };
    assert_scene_invariants(&second);
    prop_assert_eq!(first.vertices.len(), second.vertices.len(), "vertex count differs");
    prop_assert_eq!(
        first.triangle_indices.len(),
        second.triangle_indices.len(),
        "triangle count differs"
    );
    prop_assert_eq!(first.line_indices.len(), second.line_indices.len(), "line count differs");
    prop_assert_eq!(first.point_indices.len(), second.point_indices.len(), "point count differs");
    prop_assert_eq!(first.parts.len(), second.parts.len(), "part count differs");
    prop_assert_eq!(first.nodes.len(), second.nodes.len(), "node count differs");
    prop_assert_eq!(first.bounds, second.bounds, "bounds differ between decodes");
    prop_assert_eq!(first.units, second.units, "units differ between decodes");
    prop_assert!(first.vertices == second.vertices, "vertices differ between decodes");
    prop_assert!(
        first.triangle_indices == second.triangle_indices,
        "triangle indices differ between decodes"
    );
    prop_assert!(
        first.edge_indices == second.edge_indices,
        "edge indices differ between decodes"
    );
    prop_assert!(
        first.crease_indices == second.crease_indices,
        "crease indices differ between decodes"
    );
    prop_assert!(
        first.line_indices == second.line_indices,
        "line indices differ between decodes"
    );
    prop_assert!(
        first.point_indices == second.point_indices,
        "point indices differ between decodes"
    );
    prop_assert!(first.parts == second.parts, "parts differ between decodes");
    prop_assert!(first.nodes == second.nodes, "nodes differ between decodes");
    prop_assert!(
        first.materials == second.materials,
        "materials differ between decodes"
    );
}

/// Build a viewer on the scene and rasterise it. It must return (Ok or Err), never panic.
fn assert_rasterizes(scene: Scene) {
    let scene = Arc::new(scene);
    let mut viewer = Viewer3D::new(Arc::clone(&scene), Vec::new(), None);
    if let Ok((pixels, _)) = rasterize_rgba(&mut viewer, 32, 32, None) {
        prop_assert_eq!(pixels.len(), 32 * 32 * 4, "rasterised RGBA8 buffer size");
    }
}

/// Decode with the magic dispatcher and check everything whenever it accepts the stream.
/// Returns whether it decoded.
fn check_decode(bytes: &[u8]) -> bool {
    let baseline = live_scenes();
    let accepted = match decode(bytes, &Limits::TEST, None) {
        Ok(scene) => {
            assert_scene_invariants(&scene);
            assert_deterministic(bytes, &scene);
            assert_rasterizes(scene);
            true
        }
        Err(_) => false,
    };
    prop_assert_eq!(live_scenes(), baseline, "decode leaked or lost a live scene");
    accepted
}

/// Call both format-specific entry points as well; a magic mismatch is an error, a panic is not.
fn check_direct_decoders(bytes: &[u8]) {
    if let Ok(scene) = decode_u3d(bytes, &Limits::TEST, None) {
        assert_scene_invariants(&scene);
    }
    if let Ok(scene) = decode_prc(bytes, &Limits::TEST, None) {
        assert_scene_invariants(&scene);
    }
}

// ---------------------------------------------------------------------------------------------
// U3D payload builder: the format's simplest valid scene, a no-compression cube.
// ---------------------------------------------------------------------------------------------

const FILE_HEADER: u32 = 0x0044_3355;
const CHAIN: u32 = 0xFFFF_FF14;
const GROUP: u32 = 0xFFFF_FF21;
const MODEL: u32 = 0xFFFF_FF22;
const CLOD: u32 = 0xFFFF_FF31;
const BASE: u32 = 0xFFFF_FF3B;
const SHADER: u32 = 0xFFFF_FF53;
const MATERIAL: u32 = 0xFFFF_FF54;

fn block(kind: u32, data: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

fn str_bytes(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    out
}

fn chain(name: &str, kind: u32, modifiers: &[Vec<u8>]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&kind.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    let pad = (4 - ((10 + name.len()) % 4)) % 4;
    data.extend(std::iter::repeat_n(0u8, pad));
    data.extend_from_slice(&(modifiers.len() as u32).to_le_bytes());
    for m in modifiers {
        data.extend_from_slice(m);
    }
    block(CHAIN, data)
}

fn identity() -> [f32; 16] {
    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]
}

fn node(kind: u32, name: &str, parents: &[(&str, [f32; 16])], tail: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&(parents.len() as u32).to_le_bytes());
    for (parent, matrix) in parents {
        data.extend_from_slice(&str_bytes(parent));
        for v in matrix {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    data.extend_from_slice(tail);
    block(kind, data)
}

fn model_node(name: &str, parent: &str, resource: &str) -> Vec<u8> {
    let mut tail = Vec::new();
    tail.extend_from_slice(&str_bytes(resource));
    tail.extend_from_slice(&3u32.to_le_bytes());
    node(MODEL, name, &[(parent, identity())], &tail)
}

fn group_node(name: &str, parent: &str) -> Vec<u8> {
    node(GROUP, name, &[(parent, identity())], &[])
}

fn header(profile: u32, rest: usize) -> Vec<u8> {
    let data_size = 24usize;
    let total = 12 + data_size + rest;
    let mut data = Vec::new();
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&profile.to_le_bytes());
    data.extend_from_slice(&(total as u32).to_le_bytes());
    data.extend_from_slice(&(total as u64).to_le_bytes());
    data.extend_from_slice(&106u32.to_le_bytes());
    block(FILE_HEADER, data)
}

fn u3d(blocks: &[Vec<u8>]) -> Vec<u8> {
    let rest: usize = blocks.iter().map(|b| b.len()).sum();
    let mut out = header(0x04, rest);
    for b in blocks {
        out.extend_from_slice(b);
    }
    out
}

fn shading_desc(attrs: u32, dims: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&attrs.to_le_bytes());
    out.extend_from_slice(&(dims.len() as u32).to_le_bytes());
    for d in dims {
        out.extend_from_slice(&d.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

#[allow(clippy::too_many_arguments)]
fn mesh_decl(
    name: &str,
    exclude_normals: bool,
    faces: u32,
    positions: u32,
    normals: u32,
    diffuse: u32,
    specular: u32,
    texcoords: u32,
    shadings: &[Vec<u8>],
    min_res: u32,
    max_res: u32,
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&(u32::from(exclude_normals)).to_le_bytes());
    for n in [faces, positions, normals, diffuse, specular, texcoords] {
        data.extend_from_slice(&n.to_le_bytes());
    }
    data.extend_from_slice(&(shadings.len() as u32).to_le_bytes());
    for s in shadings {
        data.extend_from_slice(s);
    }
    data.extend_from_slice(&min_res.to_le_bytes());
    data.extend_from_slice(&max_res.to_le_bytes());
    for _ in 0..3 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    for _ in 0..5 {
        data.extend_from_slice(&1.0f32.to_le_bytes());
    }
    data.extend_from_slice(&0.5f32.to_le_bytes());
    data.extend_from_slice(&0.0f32.to_le_bytes());
    data.extend_from_slice(&0.1f32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    block(CLOD, data)
}

fn base_mesh_data(
    name: &str,
    faces: u32,
    pos: u32,
    positions: &[[f32; 3]],
    face_indices: &[(u32, [u32; 3])],
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&faces.to_le_bytes());
    data.extend_from_slice(&pos.to_le_bytes());
    for _ in 0..4 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    for p in positions {
        for v in p {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (shading, idx) in face_indices {
        data.extend_from_slice(&shading.to_le_bytes());
        for c in idx {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    data
}

fn shader(name: &str, material: &str) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0.5f32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0x604u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&str_bytes(material));
    block(SHADER, data)
}

fn material(name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0x3Fu32.to_le_bytes());
    for _ in 0..3 {
        data.extend_from_slice(&0.75f32.to_le_bytes());
    }
    for _ in 0..3 {
        data.extend_from_slice(&0.8f32.to_le_bytes());
    }
    for _ in 0..3 {
        data.extend_from_slice(&0.5f32.to_le_bytes());
    }
    for _ in 0..3 {
        data.extend_from_slice(&0.0f32.to_le_bytes());
    }
    data.extend_from_slice(&0.25f32.to_le_bytes());
    data.extend_from_slice(&1.0f32.to_le_bytes());
    block(MATERIAL, data)
}

const CUBE_FACES: [(u32, [u32; 3]); 12] = [
    (0, [4, 5, 6]),
    (0, [4, 6, 7]),
    (0, [1, 0, 3]),
    (0, [1, 3, 2]),
    (0, [0, 4, 7]),
    (0, [0, 7, 3]),
    (0, [5, 1, 2]),
    (0, [5, 2, 6]),
    (0, [0, 1, 5]),
    (0, [0, 5, 4]),
    (0, [3, 7, 6]),
    (0, [3, 6, 2]),
];

fn u3d_cube_positions(positions: &[[f32; 3]; 8]) -> Vec<u8> {
    let decl = mesh_decl("CubeMesh", true, 12, 8, 0, 0, 0, 0, &[shading_desc(0, &[])], 8, 8);
    let mesh_chain = chain(
        "CubeMesh",
        1,
        &[decl, shader("CubeShader", "CubeMat"), material("CubeMat")],
    );
    let root_chain = chain("CubeRoot", 0, &[group_node("CubeRoot", "")]);
    let model_chain = chain("CubeNode", 0, &[model_node("CubeNode", "CubeRoot", "CubeMesh")]);
    let base = block(BASE, base_mesh_data("CubeMesh", 12, 8, positions, &CUBE_FACES));
    u3d(&[root_chain, model_chain, mesh_chain, base])
}

fn u3d_cube() -> Vec<u8> {
    u3d_cube_positions(&[
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ])
}

// ---------------------------------------------------------------------------------------------
// PRC payload builder: one triangle in an ISO 14739-1 container with five zlib sections.
// ---------------------------------------------------------------------------------------------

struct PrcBits {
    data: Vec<u8>,
    bit: usize,
}

impl PrcBits {
    fn new() -> Self {
        Self { data: Vec::new(), bit: 0 }
    }

    fn put(&mut self, value: bool) {
        if self.bit.is_multiple_of(8) {
            self.data.push(0);
        }
        if value {
            let byte = self.data.len() - 1;
            self.data[byte] |= 0x80 >> (self.bit % 8);
        }
        self.bit += 1;
    }

    fn bits(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.put((value >> i) & 1 != 0);
        }
    }

    fn u32(&mut self, value: u32) {
        let mut left = value;
        loop {
            if left == 0 {
                self.put(false);
                return;
            }
            self.put(true);
            self.bits(left & 0xFF, 8);
            left >>= 8;
        }
    }

    fn i32(&mut self, value: i32) {
        self.u32(value as u32);
    }

    fn string(&mut self, value: &str) {
        if value.is_empty() {
            self.put(false);
            return;
        }
        self.put(true);
        self.u32(value.len() as u32);
        for byte in value.as_bytes() {
            self.bits(u32::from(*byte), 8);
        }
    }

    /// The ACOF double (ISO 14739-1 11.17). Values are encoded through the exponent entry for
    /// their IEEE-754 exponent field and then every mantissa byte literally, so any finite
    /// double whose exponent lies in the table's fast range round-trips exactly.
    fn double(&mut self, value: f64) {
        if value == 0.0 {
            self.bits(0b01, 2);
            return;
        }
        let raw = value.to_bits();
        let field = ((raw >> 52) & 0x7FF) as u32;
        let Some((code, len)) = acof_code(field) else {
            panic!("test fixture double {value} has exponent field {field:#x}, outside the ACOF fast range");
        };
        self.bits(code, len);
        self.put(raw >> 63 != 0);
        self.put(true);
        let bytes = raw.to_le_bytes();
        self.bits(u32::from(bytes[6] & 0x0F), 4);
        for p in (0..=5).rev() {
            self.put(true);
            self.bits(u32::from(bytes[p]), 8);
        }
    }

    fn finish(self) -> Vec<u8> {
        self.data
    }
}

/// `(exponent field, code, code length)` for the ACOF exponent entries around 2^-15..2^11,
/// taken from the normative table in `crates/pdf3d/src/prc/acof.rs`.
const ACOF_FAST: &[(u32, u32, u32)] = &[
    (0x3F0, 0x1ee, 11),
    (0x3F1, 0x5f, 10),
    (0x3F2, 0x2b6, 10),
    (0x3F3, 0x1de, 9),
    (0x3F4, 0xe8, 8),
    (0x3F5, 0xae, 8),
    (0x3F6, 0x1b, 7),
    (0x3F7, 0x76, 7),
    (0x3F8, 0xa, 7),
    (0x3F9, 0x8, 6),
    (0x3FA, 0xe, 6),
    (0x3FB, 0x4, 6),
    (0x3FC, 0xc, 6),
    (0x3FD, 0x3, 5),
    (0x3FE, 0x8, 4),
    (0x3FF, 0x13, 5),
    (0x400, 0x1b, 5),
    (0x401, 0x17, 5),
    (0x402, 0x12, 5),
    (0x403, 0x19, 5),
    (0x404, 0x1a, 5),
    (0x405, 0x18, 5),
    (0x406, 0x1c, 5),
    (0x407, 0x14, 5),
    (0x408, 0x5, 5),
    (0x409, 0x16, 8),
    (0x40A, 0xee2, 12),
];

fn acof_code(field: u32) -> Option<(u32, u32)> {
    ACOF_FAST
        .iter()
        .find(|(candidate, _, _)| *candidate == field)
        .map(|(_, code, len)| (*code, *len))
}

fn prc_base(b: &mut PrcBits, name: &str, referenceable: bool, ids: [u32; 3]) {
    b.u32(0);
    b.put(false);
    b.string(name);
    if referenceable {
        b.u32(ids[0]);
        b.u32(ids[1]);
        b.u32(ids[2]);
    }
}

fn prc_same_base(b: &mut PrcBits) {
    b.u32(0);
    b.put(true);
}

fn prc_graphics(b: &mut PrcBits, same: bool, style: u32) {
    b.put(same);
    if !same {
        b.u32(0);
        b.u32(style);
        b.bits(1, 8);
        b.bits(0, 8);
    }
}

fn prc_globals_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(0);
    b.u32(303);
    prc_base(&mut b, "globals", false, [0; 3]);
    b.u32(0);
    b.double(1.0);
    b.double(1.0);
    b.string("");
    b.u32(0);
    b.u32(1);
    b.double(0.0);
    b.double(0.0);
    b.double(0.0);
    b.u32(0);
    b.u32(0);
    b.u32(1);
    b.u32(702);
    prc_base(&mut b, "mat", true, [0, 0, 1]);
    b.u32(1);
    b.u32(1);
    b.u32(1);
    b.u32(1);
    b.double(1.0);
    for _ in 0..4 {
        b.double(1.0);
    }
    b.u32(0);
    b.u32(1);
    b.u32(701);
    prc_base(&mut b, "style", true, [0, 0, 2]);
    b.double(1.0);
    b.put(false);
    b.u32(0);
    b.put(true);
    b.u32(1);
    b.put(false);
    b.put(false);
    b.put(false);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.finish()
}

fn prc_tree_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(304);
    prc_base(&mut b, "tree", false, [0; 3]);
    b.u32(1);
    b.u32(311);
    prc_base(&mut b, "part", true, [0, 0, 10]);
    prc_graphics(&mut b, false, 1);
    for _ in 0..6 {
        b.double(0.0);
    }
    b.u32(1);
    b.u32(237);
    prc_base(&mut b, "mesh", true, [0, 0, 20]);
    prc_graphics(&mut b, true, 1);
    b.u32(0);
    b.u32(1);
    b.put(true);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(1);
    b.u32(310);
    prc_base(&mut b, "product", true, [0, 0, 30]);
    prc_graphics(&mut b, true, 1);
    b.u32(1);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.bits(0, 8);
    b.put(false);
    b.double(1.0);
    b.bits(0, 8);
    b.i32(0);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(302);
    prc_same_base(&mut b);
    b.u32(2);
    b.u32(1);
    b.u32(0);
    b.put(false);
    b.finish()
}

fn prc_tess_fixture(points: [[f64; 3]; 3]) -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    b.u32(9);
    for [x, y, z] in points {
        b.double(x);
        b.double(y);
        b.double(z);
    }
    b.put(true);
    b.put(false);
    b.put(true);
    b.bits(0, 8);
    b.double(1.0);
    b.u32(0);
    b.u32(0);
    b.u32(3);
    for index in 0..3 {
        b.u32(index * 3);
    }
    b.u32(1);
    b.u32(174);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0x0002);
    b.u32(0);
    b.u32(1);
    b.u32(1);
    b.u32(0);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.finish()
}

fn prc_model_fixture(root_index: u32) -> Vec<u8> {
    let uuid = [1u32, 2, 3, 4];
    let mut b = PrcBits::new();
    b.u32(0);
    b.u32(301);
    prc_base(&mut b, "model", false, [0; 3]);
    b.put(true);
    b.double(1.0);
    b.u32(1);
    for word in uuid {
        b.u32(word);
    }
    b.u32(root_index);
    b.put(true);
    b.u32(0);
    b.u32(0);
    b.finish()
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn prc_zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    } else {
        let chunks: Vec<&[u8]> = data.chunks(65_535).collect();
        for (index, chunk) in chunks.iter().enumerate() {
            out.push(u8::from(index + 1 == chunks.len()));
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn prc_file_encoded(globals: &[u8], tree: &[u8], tess: &[u8], model: &[u8]) -> Vec<u8> {
    let uuid = [1u32, 2, 3, 4];
    let mut out = vec![0u8; 107];
    out[0..3].copy_from_slice(b"PRC");
    put_u32(&mut out, 3, 8137);
    put_u32(&mut out, 7, 8137);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut out, 11 + i * 4, *word);
    }
    put_u32(&mut out, 43, 1);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut out, 47 + i * 4, *word);
    }
    put_u32(&mut out, 67, 6);
    let mut header = vec![0u8; 47];
    header[0..3].copy_from_slice(b"PRC");
    put_u32(&mut header, 3, 8137);
    put_u32(&mut header, 7, 8137);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut header, 11 + i * 4, *word);
    }
    put_u32(&mut header, 43, 0);
    out.extend_from_slice(&header);
    let mut offsets = Vec::new();
    offsets.push(107u32);
    offsets.push(out.len() as u32);
    out.extend_from_slice(globals);
    offsets.push(out.len() as u32);
    out.extend_from_slice(tree);
    offsets.push(out.len() as u32);
    out.extend_from_slice(tess);
    offsets.push(out.len() as u32);
    out.extend_from_slice(&prc_zlib_stored(&[]));
    offsets.push(out.len() as u32);
    out.extend_from_slice(&prc_zlib_stored(&[]));
    let model_start = out.len() as u32;
    out.extend_from_slice(model);
    let model_end = out.len() as u32;
    for (index, offset) in offsets.iter().enumerate() {
        put_u32(&mut out, 71 + index * 4, *offset);
    }
    put_u32(&mut out, 95, model_start);
    put_u32(&mut out, 99, model_end);
    put_u32(&mut out, 103, 0);
    out
}

fn prc_file(globals: &[u8], tree: &[u8], tess: &[u8], model: &[u8]) -> Vec<u8> {
    prc_file_encoded(
        &prc_zlib_stored(globals),
        &prc_zlib_stored(tree),
        &prc_zlib_stored(tess),
        &prc_zlib_stored(model),
    )
}

fn prc_triangle_with(points: [[f64; 3]; 3]) -> Vec<u8> {
    prc_file(
        &prc_globals_fixture(),
        &prc_tree_fixture(),
        &prc_tess_fixture(points),
        &prc_model_fixture(1),
    )
}

fn prc_triangle() -> Vec<u8> {
    prc_triangle_with([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]])
}

// ---------------------------------------------------------------------------------------------
// Input generators
// ---------------------------------------------------------------------------------------------

/// A raw payload plus the framing the PDF layer would put around it.
#[derive(Clone, Debug, Arbitrary)]
struct ByteCase {
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=5))]
    framing: u8,
    #[arbitrary(with = tear_pbt::r#gen::bytes_len(0..=2048))]
    body: Vec<u8>,
}

impl ByteCase {
    fn bytes(&self) -> Vec<u8> {
        match self.framing {
            0 => self.body.clone(),
            1 => [b"U3D\0".as_slice(), &self.body].concat(),
            2 => [b"PRC".as_slice(), &self.body].concat(),
            3 => prc_zlib_stored(&self.body),
            4 => {
                let mut out = b"U3D\0".to_vec();
                out.extend_from_slice(&prc_zlib_stored(&self.body));
                out
            }
            _ => {
                let mut out = b"PRC".to_vec();
                out.extend_from_slice(&prc_zlib_stored(&self.body));
                out
            }
        }
    }

    fn label(&self) -> &'static str {
        match self.framing {
            0 => "raw",
            1 => "u3d-magic",
            2 => "prc-magic",
            3 => "zlib",
            4 => "u3d+zlib",
            _ => "prc+zlib",
        }
    }
}

/// One grammar mutation of a valid U3D cube or PRC triangle.
#[derive(Clone, Debug, Arbitrary)]
struct MutationCase {
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    prc: bool,
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=7))]
    op: u8,
    #[arbitrary(with = tear_pbt::r#gen::u32_range(0..=u32::MAX))]
    param: u32,
}

fn mutate(base: &[u8], op: u8, param: u32) -> Vec<u8> {
    let mut bytes = base.to_vec();
    let len = bytes.len();
    match op {
        0 => {
            if len > 0 {
                let bit = (param as usize) % (len * 8);
                bytes[bit / 8] ^= 1 << (bit % 8);
            }
        }
        1 => bytes.truncate((param as usize) % (len + 1)),
        2 => {
            let at = (param as usize) % (len + 1);
            bytes.insert(at, (param >> 8) as u8);
        }
        3 => {
            if len > 0 {
                let at = (param as usize) % len;
                bytes.remove(at);
            }
        }
        4 => {
            if len >= 4 {
                let at = (param as usize).wrapping_mul(4) % (len - 3);
                bytes[at..at + 4].copy_from_slice(&param.to_le_bytes());
            }
        }
        5 => {
            if len >= 4 {
                let at = (param as usize).wrapping_mul(4) % (len - 3);
                bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            }
        }
        6 => {
            if len > 0 {
                let from = (param as usize) % len;
                let count = (((param >> 16) as usize) % (len - from)).max(1);
                let chunk = bytes[from..from + count].to_vec();
                let to = ((param >> 8) as usize) % (len + 1);
                bytes.splice(to..to, chunk).count();
            }
        }
        _ => {
            if len > 0 {
                let at = (param as usize) % len;
                bytes[at] = 0xFF;
            }
        }
    }
    bytes
}

/// Eight vertices drawn from raw f32 bit patterns: NaN, infinities, subnormals and finite
/// values all at once. A stream the decoder accepts after this must still give a finite scene.
#[derive(Clone, Debug, Arbitrary)]
struct RawCubeCase {
    #[arbitrary(with = tear_pbt::r#gen::vec(
        tear_pbt::r#gen::u32_range(0..=u32::MAX),
        24..=24
    ))]
    words: Vec<u32>,
}

impl RawCubeCase {
    fn positions(&self) -> [[f32; 3]; 8] {
        let mut positions = [[0.0f32; 3]; 8];
        for (vertex, chunk) in positions.iter_mut().zip(self.words.as_chunks::<3>().0) {
            *vertex = [
                f32::from_bits(chunk[0]),
                f32::from_bits(chunk[1]),
                f32::from_bits(chunk[2]),
            ];
        }
        positions
    }
}

/// A cube under a random positive affine transform: every vertex stays distinct and every face
/// keeps a non-degenerate normal, so the decoded topology is exactly the fixture's.
#[derive(Clone, Debug, Arbitrary)]
struct CubeCase {
    #[arbitrary(with = tear_pbt::r#gen::f32_range(0.1..=10.0))]
    sx: f32,
    #[arbitrary(with = tear_pbt::r#gen::f32_range(0.1..=10.0))]
    sy: f32,
    #[arbitrary(with = tear_pbt::r#gen::f32_range(0.1..=10.0))]
    sz: f32,
    #[arbitrary(with = tear_pbt::r#gen::f32_range(-100.0..=100.0))]
    tx: f32,
    #[arbitrary(with = tear_pbt::r#gen::f32_range(-100.0..=100.0))]
    ty: f32,
    #[arbitrary(with = tear_pbt::r#gen::f32_range(-100.0..=100.0))]
    tz: f32,
}

impl CubeCase {
    fn positions(&self) -> [[f32; 3]; 8] {
        let base = [
            [-1.0f32, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        base.map(|p| [p[0] * self.sx + self.tx, p[1] * self.sy + self.ty, p[2] * self.sz + self.tz])
    }
}

/// A PRC triangle whose three vertices are always distinct and non-collinear. Coordinates are
/// multiples of 1/8 in -64..96, whose IEEE-754 exponent fields are all in the ACOF fast range.
#[derive(Clone, Debug, Arbitrary)]
struct TriangleCase {
    #[arbitrary(with = tear_pbt::r#gen::i16_range(-512..=512))]
    x: i16,
    #[arbitrary(with = tear_pbt::r#gen::i16_range(-512..=512))]
    y: i16,
    #[arbitrary(with = tear_pbt::r#gen::i16_range(-512..=512))]
    z: i16,
    #[arbitrary(with = tear_pbt::r#gen::i16_range(1..=256))]
    dx: i16,
    #[arbitrary(with = tear_pbt::r#gen::i16_range(1..=256))]
    dy: i16,
}

impl TriangleCase {
    fn points(&self) -> [[f64; 3]; 3] {
        let scale = 0.125f64;
        let x = f64::from(self.x) * scale;
        let y = f64::from(self.y) * scale;
        let z = f64::from(self.z) * scale;
        [
            [x, y, z],
            [x + f64::from(self.dx) * scale, y, z],
            [x, y + f64::from(self.dy) * scale, z],
        ]
    }
}

// ---------------------------------------------------------------------------------------------
// Properties: raw and magic-prefixed streams
// ---------------------------------------------------------------------------------------------

#[tear_pbt::test]
fn prop_arbitrary_and_magic_prefixed_streams_never_panic(cx: &mut PropCx, case: ByteCase) {
    let bytes = case.bytes();
    cx.collect(case.label());
    cx.target(bytes.len() as f64, "input_len");
    let _guard = live_guard();
    let baseline = live_scenes();
    let accepted = check_decode(&bytes);
    check_direct_decoders(&bytes);
    prop_assert_eq!(live_scenes(), baseline, "a decoder leaked a live scene");
    cx.collect(if accepted { "accepted" } else { "rejected" });
}

#[tear_pbt::test]
fn prop_grammar_mutated_u3d_and_prc_never_panic(cx: &mut PropCx, case: MutationCase) {
    let base = if case.prc { prc_triangle() } else { u3d_cube() };
    let bytes = mutate(&base, case.op, case.param);
    cx.collect(if case.prc { "prc" } else { "u3d" });
    cx.collect(match case.op {
        0 => "bit-flip",
        1 => "truncate",
        2 => "insert",
        3 => "delete",
        4 => "overwrite-u32",
        5 => "overwrite-max-u32",
        6 => "duplicate",
        _ => "byte-set",
    });
    let _guard = live_guard();
    let baseline = live_scenes();
    let accepted = check_decode(&bytes);
    check_direct_decoders(&bytes);
    prop_assert_eq!(live_scenes(), baseline, "a mutated stream leaked a live scene");
    cx.target(bytes.len() as f64, "mutated_len");
    cx.collect(if accepted { "accepted" } else { "rejected" });
}

#[tear_pbt::test]
fn prop_arbitrary_f32_cube_coordinates_are_rejected_or_finite(cx: &mut PropCx, case: RawCubeCase) {
    let bytes = u3d_cube_positions(&case.positions());
    cx.collect("raw-f32-cube");
    let _guard = live_guard();
    let baseline = live_scenes();
    let accepted = check_decode(&bytes);
    check_direct_decoders(&bytes);
    prop_assert_eq!(live_scenes(), baseline, "a raw-f32 stream leaked a live scene");
    cx.collect(if accepted { "accepted" } else { "rejected" });
}

// ---------------------------------------------------------------------------------------------
// Properties: valid parameterised scenes round-trip
// ---------------------------------------------------------------------------------------------

fn assert_contains(bounds: reader_3d::Bounds, points: &[[f64; 3]]) {
    for point in points {
        for (axis, value) in point.iter().enumerate() {
            let min = [bounds.min.x, bounds.min.y, bounds.min.z][axis];
            let max = [bounds.max.x, bounds.max.y, bounds.max.z][axis];
            let tolerance = 1e-4 * (1.0 + value.abs());
            prop_assert!(
                min <= *value + tolerance && *value <= max + tolerance,
                "bounds {min}..{max} do not contain {value} on axis {axis}"
            );
        }
    }
}

#[tear_pbt::test]
fn prop_parameterised_u3d_cube_round_trips(cx: &mut PropCx, case: CubeCase) {
    let positions = case.positions();
    let bytes = u3d_cube_positions(&positions);
    cx.collect("affine-cube");
    let _guard = live_guard();
    let baseline = live_scenes();
    let scene = match decode(&bytes, &Limits::TEST, None) {
        Ok(scene) => scene,
        Err(error) => {
            prop_assert!(false, "a valid U3D cube failed to decode: {error:?}");
            return;
        }
    };
    assert_scene_invariants(&scene);
    prop_assert_eq!(scene.triangle_count(), 12, "cube triangle count");
    // The fixture's 12 triangles split into 26 distinct position/normal pairs: the
    // decoder welds identical corners and keeps the flat normal a triangle computes.
    prop_assert_eq!(scene.vertices.len(), 26, "cube vertex count");
    let points: Vec<[f64; 3]> = positions
        .iter()
        .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
        .collect();
    assert_contains(scene.bounds, &points);
    assert_deterministic(&bytes, &scene);
    assert_rasterizes(scene);
    prop_assert_eq!(live_scenes(), baseline, "round-trip leaked a live scene");
}

#[tear_pbt::test]
fn prop_parameterised_prc_triangle_round_trips(cx: &mut PropCx, case: TriangleCase) {
    let points = case.points();
    let bytes = prc_triangle_with(points);
    cx.collect("acof-triangle");
    let _guard = live_guard();
    let baseline = live_scenes();
    let scene = match decode(&bytes, &Limits::TEST, None) {
        Ok(scene) => scene,
        Err(error) => {
            prop_assert!(false, "a valid PRC triangle failed to decode: {error:?}");
            return;
        }
    };
    assert_scene_invariants(&scene);
    prop_assert_eq!(scene.triangle_count(), 1, "triangle count");
    prop_assert_eq!(scene.vertices.len(), 3, "triangle vertex count");
    assert_contains(scene.bounds, &points);
    assert_deterministic(&bytes, &scene);
    assert_rasterizes(scene);
    prop_assert_eq!(live_scenes(), baseline, "round-trip leaked a live scene");
}

// ---------------------------------------------------------------------------------------------
// Properties: sub-parsers under tight limits
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Arbitrary)]
struct SubCase {
    #[arbitrary(with = tear_pbt::r#gen::bytes_len(0..=1024))]
    data: Vec<u8>,
    #[arbitrary(with = tear_pbt::r#gen::bool())]
    no_compression: bool,
    #[arbitrary(with = tear_pbt::r#gen::u32_range(0..=10_001))]
    authoring: u32,
    #[arbitrary(with = tear_pbt::r#gen::u8_range(0..=3))]
    prefix: u8,
}

impl SubCase {
    fn prefixed(&self) -> Vec<u8> {
        match self.prefix {
            0 => self.data.clone(),
            1 => [b"U3D\0".as_slice(), &self.data].concat(),
            2 => [b"PRC".as_slice(), &self.data].concat(),
            _ => prc_zlib_stored(&self.data),
        }
    }
}

#[tear_pbt::test]
fn prop_u3d_arithmetic_and_header_subparsers_never_panic(cx: &mut PropCx, case: SubCase) {
    let limits = Limits::TEST;
    let mut budget = Budget::new(&limits, None);
    let prefixed = case.prefixed();
    let _ = parse_file_header(&prefixed, &limits, &mut budget);
    let _ = parse_file_header(&case.data, &limits, &mut budget);

    let mut decoder = ArithmeticDecoder::new(&case.data, case.no_compression, &limits);
    for _ in 0..48 {
        let _ = decoder.read_u8();
        let _ = decoder.read_u16();
        let _ = decoder.read_u32();
        let _ = decoder.read_u64();
        let _ = decoder.read_i32();
        let _ = decoder.read_f32();
        let _ = decoder.read_f64();
        let _ = decoder.read_compressed_u32(Context::static_ctx(7));
        let _ = decoder.read_compressed_u16(Context::dynamic(3));
        let _ = decoder.read_compressed_u8(Context::static_ctx(0));
    }
    let _ = decoder.read_string();
    prop_assert!(
        decoder.symbols() <= limits.max_symbols,
        "arithmetic decoder exceeded max_symbols: {}",
        decoder.symbols()
    );
    cx.collect("arithmetic");
    cx.target(case.data.len() as f64, "input_len");
}

#[tear_pbt::test]
fn prop_prc_bitreader_container_and_tessellation_never_panic(cx: &mut PropCx, case: SubCase) {
    let limits = Limits::TEST;
    let mut reader = PrcBitReader::new(
        &case.data,
        limits.max_indices.min(usize::MAX as u64) as usize,
        limits.max_string,
    );
    for _ in 0..64 {
        let _ = reader.read_bit();
        let _ = reader.read_u8();
        let _ = reader.read_u32();
        let _ = reader.read_i32();
        let _ = reader.read_f32();
        let _ = reader.read_string();
        let _ = reader.read_u32_var_bits(13);
        let _ = reader.read_i32_var_bits(13);
        let _ = reader.read_double();
        let _ = reader.read_compressed_int_array();
    }

    let mut budget = Budget::new(&limits, None);
    let prefixed = case.prefixed();
    let _ = container::parse(&prefixed, &limits, &mut budget);
    let _ = container::parse(&case.data, &limits, &mut budget);
    let _ = tess::parse(&case.data, case.authoring, &limits, &mut budget);

    let mut inflate_budget = Budget::new(&limits, None);
    let _ = reader_3d::inflate_bounded(&case.data, &limits, &mut inflate_budget);
    let stored = prc_zlib_stored(&case.data);
    if let Ok(inflated) = reader_3d::inflate_bounded(&stored, &limits, &mut inflate_budget) {
        prop_assert_eq!(inflated, case.data, "stored zlib did not round-trip");
    }
    cx.collect("prc-bitstream");
    cx.target(case.data.len() as f64, "input_len");
}

// ---------------------------------------------------------------------------------------------
// Shrinking proof
// ---------------------------------------------------------------------------------------------

#[test]
fn pbt_shrinks_a_planted_byte_failure_and_emits_a_replay_token() {
    let result = property(r#gen::vec(r#gen::u8_range(0..=9), 0..=32), |cx, data: Vec<u8>| {
        cx.target(data.len() as f64, "len");
        assert!(!data.contains(&7), "planted failure: input contains a 7");
    })
    .seed(1)
    .runs(200)
    .failure_dir("none")
    .run();
    let report = result.expect_err("the planted failure must be found");
    let token = report
        .token
        .as_deref()
        .expect("a failure report carries a replay token");
    assert!(token.starts_with("tpbt1_"), "unexpected token: {token}");
    assert_eq!(
        report.minimal_counterexample.as_deref(),
        Some("[7]"),
        "the shrinker must reduce the counterexample to exactly the offending byte"
    );
    assert!(
        report.initial_atoms > report.minimal_atoms,
        "the counterexample was not shrunk: {} -> {}",
        report.initial_atoms,
        report.minimal_atoms
    );
    println!(
        "shrunk {} -> {} atoms, replay token {token}",
        report.initial_atoms, report.minimal_atoms
    );
}

