//! Cheap end-to-end tests for the 3D decoder, camera and viewer.
//!
//! The fixtures are built in memory: a cube in the no-compression profile with a
//! PNG texture and materials, and a compressed progressive mesh encoded with the
//! same arithmetic grammar the decoder reads. No files, no timing, no network.

use reader_3d::budget::Limits;
use reader_3d::camera::{Camera, Clipping, OrthoBinding, Projection};
use reader_3d::clip::CrossSection;
use reader_3d::lighting::{LightingScheme, RenderMode};
use reader_3d::math::{Aabb, Mat3, Mat4, Quat, Vec3};
use reader_3d::scene::Bounds;
use reader_3d::u3d::bitstream::{ArithmeticDecoder, Context};
use reader_3d::viewer::{GoTo3DViewTarget, NodeOverride, ViewSpec, Viewer3D};
use reader_3d::{decode_u3d, live_scenes};
use rustc_hash::FxHashMap;
use std::sync::Arc;

// --- U3D framing -----------------------------------------------------------

const FILE_HEADER: u32 = 0x0044_3355;
const CHAIN: u32 = 0xFFFF_FF14;
const GROUP: u32 = 0xFFFF_FF21;
const MODEL: u32 = 0xFFFF_FF22;
const LIGHT: u32 = 0xFFFF_FF23;
const VIEW: u32 = 0xFFFF_FF24;
const CLOD: u32 = 0xFFFF_FF31;
const BASE: u32 = 0xFFFF_FF3B;
const PROGRESSIVE: u32 = 0xFFFF_FF3C;
const SHADING: u32 = 0xFFFF_FF45;
const LIGHT_RES: u32 = 0xFFFF_FF51;
const VIEW_RES: u32 = 0xFFFF_FF52;
const SHADER: u32 = 0xFFFF_FF53;
const MATERIAL: u32 = 0xFFFF_FF54;
const TEXTURE: u32 = 0xFFFF_FF55;
const TEXTURE_CONT: u32 = 0xFFFF_FF5C;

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
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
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

fn model_node(
    name: &str,
    parent: &str,
    matrix: [f32; 16],
    resource: &str,
    visibility: u32,
) -> Vec<u8> {
    let mut tail = Vec::new();
    tail.extend_from_slice(&str_bytes(resource));
    tail.extend_from_slice(&visibility.to_le_bytes());
    node(MODEL, name, &[(parent, matrix)], &tail)
}

fn group_node(name: &str, parent: &str, matrix: [f32; 16]) -> Vec<u8> {
    node(GROUP, name, &[(parent, matrix)], &[])
}

fn header(profile: u32, units: f64, rest: usize) -> Vec<u8> {
    let data_size = if profile & 0x8 != 0 { 32usize } else { 24 };
    let total = 12 + data_size + rest;
    let mut data = Vec::new();
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&profile.to_le_bytes());
    data.extend_from_slice(&(total as u32).to_le_bytes());
    data.extend_from_slice(&(total as u64).to_le_bytes());
    data.extend_from_slice(&106u32.to_le_bytes());
    if data_size == 32 {
        data.extend_from_slice(&units.to_le_bytes());
    }
    block(FILE_HEADER, data)
}

fn u3d(profile: u32, units: f64, blocks: &[Vec<u8>]) -> Vec<u8> {
    let rest: usize = blocks.iter().map(|b| b.len()).sum();
    let mut out = header(profile, units, rest);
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

/// The 100-byte declaration several exporters emit: no crease/update/
/// tolerance and no BoneCount after the five inverse-quantisation factors.
fn compact_mesh_decl(name: &str, faces: u32, positions: u32, shadings: &[Vec<u8>]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    for n in [faces, positions, 0, 0, 0, 0] {
        data.extend_from_slice(&n.to_le_bytes());
    }
    data.extend_from_slice(&(shadings.len() as u32).to_le_bytes());
    for s in shadings {
        data.extend_from_slice(s);
    }
    data.extend_from_slice(&positions.to_le_bytes());
    data.extend_from_slice(&positions.to_le_bytes());
    for _ in 0..3 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    for _ in 0..5 {
        data.extend_from_slice(&1.0f32.to_le_bytes());
    }
    block(CLOD, data)
}

fn base_mesh(
    name: &str,
    faces: u32,
    pos: u32,
    tex: u32,
    positions: &[[f32; 3]],
    texcoords: &[[f32; 4]],
    face_indices: &[(u32, [u32; 3], [u32; 3])],
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&faces.to_le_bytes());
    data.extend_from_slice(&pos.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&tex.to_le_bytes());
    for p in positions {
        for v in p {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for t in texcoords {
        for v in t {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (shading, p, t) in face_indices {
        data.extend_from_slice(&shading.to_le_bytes());
        for c in p.iter() {
            data.extend_from_slice(&c.to_le_bytes());
        }
        for c in t.iter() {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    block(BASE, data)
}

fn shading_modifier(name: &str, chain_index: u32, shader: &str) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&chain_index.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&str_bytes(shader));
    block(SHADING, data)
}

fn shader(name: &str, material: &str, texture: Option<&str>) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    // Real exporters commonly write ShadingAttributes = 0 for the default
    // lit material; lighting comes from ISO 32000 /LS at display time.
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0.5f32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0x604u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&(u32::from(texture.is_some())).to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&str_bytes(material));
    if let Some(name) = texture {
        data.extend_from_slice(&str_bytes(name));
        data.extend_from_slice(&1.0f32.to_le_bytes());
        data.push(0);
        data.push(0);
        data.extend_from_slice(&1.0f32.to_le_bytes());
        data.push(0);
        for _ in 0..32 {
            data.extend_from_slice(&0.0f32.to_le_bytes());
        }
        data.push(0);
    }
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

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xb6, 0x0d,
    0x24, 0x00, 0x00, 0x00, 0x13, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x0c, 0x81, 0x34, 0x08, 0x34, 0x00, 0x00, 0x49, 0x49, 0x09, 0x78, 0x28, 0xa0, 0xdb, 0x77,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn texture_decl(name: &str, width: u32, height: u32, image_type: u8, bytes: usize) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&height.to_le_bytes());
    data.extend_from_slice(&width.to_le_bytes());
    data.push(image_type);
    data.extend_from_slice(&1u32.to_le_bytes());
    data.push(2); // PNG
    data.push(0x0F);
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(bytes as u32).to_le_bytes());
    block(TEXTURE, data)
}

fn texture_cont(name: &str, index: u32, bytes: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&index.to_le_bytes());
    data.extend_from_slice(bytes);
    block(TEXTURE_CONT, data)
}

const LINE_SET: u32 = 0xFFFF_FF37;
const LINE_CONT: u32 = 0xFFFF_FF3F;
const POINT_SET: u32 = 0xFFFF_FF36;
const POINT_CONT: u32 = 0xFFFF_FF3E;

fn primitive_decl(
    kind: u32,
    name: &str,
    count: u32,
    positions: u32,
    min_res: u32,
    max_res: u32,
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&count.to_le_bytes());
    data.extend_from_slice(&positions.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&shading_desc(0, &[]));
    data.extend_from_slice(&min_res.to_le_bytes());
    data.extend_from_slice(&max_res.to_le_bytes());
    for _ in 0..3 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    for _ in 0..5 {
        data.extend_from_slice(&1.0f32.to_le_bytes());
    }
    for _ in 0..3 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    data.extend_from_slice(&0u32.to_le_bytes());
    block(kind, data)
}

fn line_or_point_cont(
    name: &str,
    start: u32,
    end: u32,
    positions: &[[f32; 3]],
    counts: &[u32],
    line: bool,
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&start.to_le_bytes());
    data.extend_from_slice(&end.to_le_bytes());
    for (i, p) in positions.iter().enumerate() {
        data.extend_from_slice(&0u32.to_le_bytes()); // split (unused in no-compression)
        data.push(0);
        data.extend_from_slice(&(p[0] as u32).to_le_bytes());
        data.extend_from_slice(&(p[1] as u32).to_le_bytes());
        data.extend_from_slice(&(p[2] as u32).to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes()); // new normals
        data.extend_from_slice(&counts[i].to_le_bytes());
        for prim in 0..counts[i] {
            data.extend_from_slice(&0u32.to_le_bytes()); // shading
            if line {
                data.extend_from_slice(&0u32.to_le_bytes()); // first position
                data.extend_from_slice(&0u32.to_le_bytes());
                data.extend_from_slice(&0u32.to_le_bytes());
            } else {
                data.extend_from_slice(&0u32.to_le_bytes()); // normal index
            }
            let _ = prim;
        }
    }
    data
}

fn view_resource(name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&str_bytes(""));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..4 {
        data.extend_from_slice(&0.0f32.to_le_bytes());
    }
    data.extend_from_slice(&0.0f32.to_le_bytes());
    data.extend_from_slice(&1.0f32.to_le_bytes());
    block(VIEW_RES, data)
}

fn view_node(name: &str, parent: &str, matrix: [f32; 16], resource: &str) -> Vec<u8> {
    let mut tail = Vec::new();
    tail.extend_from_slice(&str_bytes(resource));
    tail.extend_from_slice(&0u32.to_le_bytes());
    tail.extend_from_slice(&0.1f32.to_le_bytes());
    tail.extend_from_slice(&100.0f32.to_le_bytes());
    tail.extend_from_slice(&45.0f32.to_le_bytes());
    for _ in 0..4 {
        tail.extend_from_slice(&0.0f32.to_le_bytes());
    }
    for _ in 0..2 {
        tail.extend_from_slice(&0u32.to_le_bytes());
    }
    node(VIEW, name, &[(parent, matrix)], &tail)
}

fn light_resource(name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&1u32.to_le_bytes());
    data.push(0);
    for _ in 0..4 {
        data.extend_from_slice(&0.75f32.to_le_bytes());
    }
    for _ in 0..3 {
        data.extend_from_slice(&0.0f32.to_le_bytes());
    }
    data.extend_from_slice(&0.0f32.to_le_bytes());
    data.extend_from_slice(&1.0f32.to_le_bytes());
    block(LIGHT_RES, data)
}

fn light_node(name: &str, parent: &str, matrix: [f32; 16], resource: &str) -> Vec<u8> {
    node(LIGHT, name, &[(parent, matrix)], &str_bytes(resource))
}

fn cube_file() -> Vec<u8> {
    cube_file_variant(false, "")
}

/// A cube whose ShadingModifier can live on the node chain instead of the
/// resource chain, and whose root can use "<NULL>" for the world parent.
fn cube_file_variant(node_shading: bool, root_parent: &str) -> Vec<u8> {
    let positions = [
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let tex = [
        [0.0, 0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 0.0],
        [1.0, 1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
    ];
    let faces = [
        (0, [4, 5, 6], [0, 1, 2]),
        (0, [4, 6, 7], [0, 2, 3]),
        (0, [1, 0, 3], [0, 1, 2]),
        (0, [1, 3, 2], [0, 2, 3]),
        (0, [0, 4, 7], [0, 1, 2]),
        (0, [0, 7, 3], [0, 2, 3]),
        (0, [5, 1, 2], [0, 1, 2]),
        (0, [5, 2, 6], [0, 2, 3]),
        (0, [0, 1, 5], [0, 1, 2]),
        (0, [0, 5, 4], [0, 2, 3]),
        (0, [3, 7, 6], [0, 1, 2]),
        (0, [3, 6, 2], [0, 2, 3]),
    ];
    let decl = mesh_decl(
        "CubeMesh",
        true,
        12,
        8,
        0,
        0,
        0,
        4,
        &[shading_desc(0, &[2])],
        8,
        8,
    );
    let mut mesh_modifiers = vec![decl];
    if !node_shading {
        mesh_modifiers.push(shading_modifier("CubeMesh", 1, "CubeShader"));
    }
    mesh_modifiers.push(shader("CubeShader", "CubeMat", Some("CubeTex")));
    mesh_modifiers.push(material("CubeMat"));
    mesh_modifiers.push(texture_decl("CubeTex", 2, 2, 0x0F, PNG.len()));
    let mesh_chain = chain("CubeMesh", 1, &mesh_modifiers);
    let root_chain = chain(
        "CubeRoot",
        0,
        &[group_node("CubeRoot", root_parent, identity())],
    );
    let mut node_modifiers = vec![model_node(
        "CubeNode",
        "CubeRoot",
        identity(),
        "CubeMesh",
        3,
    )];
    if node_shading {
        node_modifiers.push(shading_modifier("CubeNode", 1, "CubeShader"));
    }
    let model_chain = chain("CubeNode", 0, &node_modifiers);
    let view_chain = chain(
        "CubeView",
        0,
        &[view_node("CubeView", "", identity(), "CubeViewRes")],
    );
    let light_chain = chain(
        "CubeLight",
        0,
        &[light_node("CubeLight", "", identity(), "CubeLightRes")],
    );
    u3d(
        0x0C,
        0.001,
        &[
            root_chain,
            model_chain,
            mesh_chain,
            block(
                BASE,
                base_mesh_data("CubeMesh", 12, 8, 4, &positions, &tex, &faces),
            ),
            view_chain,
            view_resource("CubeViewRes"),
            light_chain,
            light_resource("CubeLightRes"),
            texture_cont("CubeTex", 0, PNG),
        ],
    )
}

fn base_mesh_data(
    name: &str,
    faces: u32,
    pos: u32,
    tex: u32,
    positions: &[[f32; 3]],
    texcoords: &[[f32; 4]],
    face_indices: &[(u32, [u32; 3], [u32; 3])],
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&faces.to_le_bytes());
    data.extend_from_slice(&pos.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&tex.to_le_bytes());
    for p in positions {
        for v in p {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for t in texcoords {
        for v in t {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (shading, p, t) in face_indices {
        data.extend_from_slice(&shading.to_le_bytes());
        for c in 0..3 {
            data.extend_from_slice(&p[c].to_le_bytes());
            data.extend_from_slice(&t[c].to_le_bytes());
        }
    }
    data
}

// --- arithmetic encoder (test mirror of the decoder) -----------------------

#[derive(Clone, Debug)]
struct Hist {
    entries: Vec<(u32, u32)>,
}

impl Default for Hist {
    fn default() -> Self {
        Self {
            entries: vec![(0, 1)],
        }
    }
}

impl Hist {
    fn total(&self) -> u32 {
        self.entries.iter().map(|&(_, c)| c).sum()
    }
    fn find(&self, sym: u32) -> Option<(u32, u32)> {
        let mut cum = 0;
        for &(s, c) in &self.entries {
            if s == sym {
                return Some((cum, c));
            }
            cum += c;
        }
        None
    }
    fn add(&mut self, sym: u32) {
        if sym > 0xFFFF {
            return;
        }
        if self.total() >= 0x1FFF {
            for (_, c) in &mut self.entries {
                *c >>= 1;
            }
            self.entries.retain(|&(s, c)| c > 0 || s == 0);
            if let Some((_, c)) = self.entries.iter_mut().find(|(s, _)| *s == 0) {
                *c += 1;
            } else {
                self.entries.push((0, 1));
                self.entries.sort_unstable_by_key(|&(s, _)| s);
            }
        }
        match self.entries.binary_search_by_key(&sym, |&(s, _)| s) {
            Ok(i) => self.entries[i].1 += 1,
            Err(i) => self.entries.insert(i, (sym, 1)),
        }
    }
}

struct BitsOut {
    data: Vec<u8>,
    bit: usize,
}

impl BitsOut {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            bit: 0,
        }
    }
    fn write(&mut self, b: u32) {
        let byte = self.bit >> 3;
        if byte == self.data.len() {
            self.data.push(0);
        }
        if b & 1 != 0 {
            self.data[byte] |= 1 << (self.bit & 7);
        }
        self.bit += 1;
    }
}

struct Enc {
    out: BitsOut,
    low: u32,
    high: u32,
    under: u32,
    hist: FxHashMap<u32, Hist>,
}

impl Enc {
    fn new() -> Self {
        Self {
            out: BitsOut::new(),
            low: 0,
            high: 0xFFFF,
            under: 0,
            hist: FxHashMap::default(),
        }
    }

    fn initial(&self) -> bool {
        self.low == 0 && self.high == 0xFFFF && self.under == 0
    }

    fn emit(&mut self, bit: u32) {
        self.out.write(bit);
        for _ in 0..self.under {
            self.out.write(bit ^ 1);
        }
        self.under = 0;
    }

    fn encode(&mut self, cum: u32, freq: u32, total: u32) {
        let range = u64::from(self.high + 1 - self.low);
        let new_low = u64::from(self.low) + range * u64::from(cum) / u64::from(total);
        let new_high = u64::from(self.low) + range * u64::from(cum + freq) / u64::from(total) - 1;
        self.low = new_low as u32;
        self.high = new_high as u32;
        loop {
            if self.high < 0x8000 {
                self.emit(0);
                self.low <<= 1;
                self.high = (self.high << 1) | 1;
            } else if self.low >= 0x8000 {
                self.emit(1);
                self.low = (self.low - 0x8000) << 1;
                self.high = ((self.high - 0x8000) << 1) | 1;
            } else if self.low >= 0x4000 && self.high < 0xC000 {
                self.under += 1;
                self.low = (self.low - 0x4000) << 1;
                self.high = ((self.high - 0x4000) << 1) | 1;
            } else {
                break;
            }
        }
    }

    fn write_u8(&mut self, v: u8) {
        if self.initial() {
            for i in 0..8 {
                self.out.write((v >> i) as u32 & 1);
            }
        } else {
            self.encode(u32::from(rev8(v)), 1, 256);
        }
    }

    fn write_u16(&mut self, v: u16) {
        self.write_u8(v as u8);
        self.write_u8((v >> 8) as u8);
    }

    fn write_u32(&mut self, v: u32) {
        self.write_u16(v as u16);
        self.write_u16((v >> 16) as u16);
    }

    fn static_symbol(&mut self, range: u32, value: u32) {
        if range == 1 {
            assert_eq!(value, 0);
            return;
        }
        self.encode(value, 1, range);
    }

    fn dynamic(&mut self, id: u32, value: u32) -> bool {
        let mut hist = self.hist.remove(&id).unwrap_or_default();
        let total = hist.total();
        let sym = value.wrapping_add(1);
        let existing = if sym <= 0xFFFF { hist.find(sym) } else { None };
        if let Some((cum, freq)) = existing {
            self.encode(cum, freq, total);
            hist.add(sym);
            self.hist.insert(id, hist);
            true
        } else {
            let (cum, freq) = hist.find(0).unwrap_or((0, 1));
            self.encode(cum, freq, total);
            hist.add(0);
            self.hist.insert(id, hist);
            false
        }
    }

    fn comp_u32(&mut self, ctx: Context, value: u32) {
        match ctx {
            Context::Static { range } => {
                if range == 0 || range > 0x3FFE {
                    self.write_u32(value);
                } else {
                    self.static_symbol(range, value);
                }
            }
            Context::Dynamic { id } => {
                if !self.dynamic(id, value) {
                    self.write_u32(value);
                    if value < 0x10000 {
                        let mut hist = self.hist.remove(&id).unwrap_or_default();
                        hist.add(value + 1);
                        self.hist.insert(id, hist);
                    }
                }
            }
        }
    }

    fn comp_u16(&mut self, ctx: Context, value: u16) {
        match ctx {
            Context::Static { range } => {
                if range == 0 || range > 0x3FFE {
                    self.write_u16(value);
                } else {
                    self.static_symbol(range, u32::from(value));
                }
            }
            Context::Dynamic { id } => {
                if !self.dynamic(id, u32::from(value)) {
                    self.write_u16(value);
                    let mut hist = self.hist.remove(&id).unwrap_or_default();
                    hist.add(u32::from(value) + 1);
                    self.hist.insert(id, hist);
                }
            }
        }
    }

    fn comp_u8(&mut self, ctx: Context, value: u8) {
        match ctx {
            Context::Static { range } => {
                if range == 0 || range > 0x3FFE {
                    self.write_u8(value);
                } else {
                    self.static_symbol(range, u32::from(value));
                }
            }
            Context::Dynamic { id } => {
                if !self.dynamic(id, u32::from(value)) {
                    self.write_u8(value);
                    let mut hist = self.hist.remove(&id).unwrap_or_default();
                    hist.add(u32::from(value) + 1);
                    self.hist.insert(id, hist);
                }
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.under += 1;
        if self.low < 0x4000 {
            self.emit(0);
        } else {
            self.emit(1);
        }
        while !self.out.bit.is_multiple_of(8) {
            self.out.write(0);
        }
        self.out.data
    }
}

const fn rev8(v: u8) -> u8 {
    const T: [u8; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];
    (T[(v & 0x0F) as usize] << 4) | T[(v >> 4) as usize]
}

fn static_c(r: u32) -> Context {
    Context::Static { range: r }
}

fn dyn_c(id: u32) -> Context {
    Context::Dynamic { id }
}

fn tetra_file(new_face_count: u32) -> Vec<u8> {
    let decl = mesh_decl(
        "TetMesh",
        true,
        4,
        4,
        0,
        0,
        0,
        0,
        &[shading_desc(0, &[])],
        0,
        4,
    );
    let mesh_chain = chain(
        "TetMesh",
        1,
        &[
            decl,
            shading_modifier("TetMesh", 1, "TetShader"),
            shader("TetShader", "TetMat", None),
            material("TetMat"),
        ],
    );
    let model_chain = chain(
        "TetNode",
        0,
        &[model_node("TetNode", "", identity(), "TetMesh", 3)],
    );

    let mut enc = Enc::new();

    // Update 0: add the first position; no faces.
    enc.comp_u32(static_c(0), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 0);
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 0);
    enc.comp_u32(dyn_c(0x16), 0);
    enc.comp_u32(dyn_c(0x17), 0);

    // Update 1: add p1.
    enc.comp_u32(static_c(1), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 0);
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 1);
    enc.comp_u32(dyn_c(0x16), 0);
    enc.comp_u32(dyn_c(0x17), 0);

    // Update 2: add p2 and one face (split p0, new p2, third p1).
    enc.comp_u32(static_c(2), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 1);
    enc.comp_u32(dyn_c(0x41), 0); // shading (uACContextShadingID)
    enc.comp_u8(dyn_c(0x02), 1); // left
    enc.comp_u8(dyn_c(0x03), 2); // global third
    enc.comp_u32(static_c(2), 1); // p1
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 0);
    enc.comp_u32(dyn_c(0x16), 1);
    enc.comp_u32(dyn_c(0x17), 0);

    // Update 3: split p1, add p3 and two new faces.
    enc.comp_u32(static_c(3), 1);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), new_face_count);
    if new_face_count <= 2 {
        for third in [0u32, 2] {
            enc.comp_u32(dyn_c(0x41), 0);
            enc.comp_u8(dyn_c(0x02), 1);
            enc.comp_u8(dyn_c(0x03), 2);
            enc.comp_u32(static_c(3), third);
        }
    }
    // Stay/move for the one face using p1: it stays, predicted as stay (2).
    enc.comp_u8(dyn_c(0x0F + 2), 0);
    enc.comp_u8(dyn_c(0x14), 1); // negative x
    enc.comp_u32(dyn_c(0x15), 1);
    enc.comp_u32(dyn_c(0x16), 0);
    enc.comp_u32(dyn_c(0x17), 1);
    let payload = enc.finish();

    let progressive = {
        let mut data = Vec::new();
        data.extend_from_slice(&str_bytes("TetMesh"));
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(&payload);
        block(PROGRESSIVE, data)
    };
    u3d(0x00, 1.0, &[mesh_chain, model_chain, progressive])
}

fn bounds() -> Bounds {
    Bounds::from_aabb(Aabb::new(
        Vec3::new(-1.0, -1.0, -1.0),
        Vec3::new(1.0, 1.0, 1.0),
    ))
}

fn approx(a: f64, b: f64, eps: f64) {
    assert!((a - b).abs() <= eps, "{a} != {b}");
}

// --- tests -----------------------------------------------------------------

#[test]
fn header_and_live_counter() {
    let file = cube_file();
    // Three alive at once: another test's scene coming and going cannot make
    // the counter drop below them, so this is not a parallel-test race.
    let a = decode_u3d(&file, &Limits::TEST, None).expect("cube decodes");
    let b = decode_u3d(&file, &Limits::TEST, None).expect("cube decodes");
    let c = decode_u3d(&file, &Limits::TEST, None).expect("cube decodes");
    assert!(live_scenes() >= 3);
    drop(a);
    drop(b);
    drop(c);
}

#[test]
fn uncompressed_cube_decodes() {
    let file = cube_file();
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("cube decodes");
    assert_eq!(scene.triangle_count(), 12);
    assert!(scene.vertices.len() >= 24);
    assert_eq!(scene.parts.len(), 1);
    assert!(scene.bounds.radius > 1.5);
    assert!(scene.edge_indices.len() >= 36);
    assert!(!scene.crease_indices.is_empty());
    let model = scene
        .nodes
        .iter()
        .find(|n| n.name == "CubeNode")
        .expect("model node");
    assert_eq!(model.kind, reader_3d::scene::NodeKind::Model);
    assert!(model.parts.len() == 1);
    let mat = &scene.materials[0];
    assert_eq!(mat.name, "CubeMat");
    assert_eq!(mat.texture, Some(0));
    assert!(!mat.unlit, "ShadingAttributes = 0 is a lit default");
    assert!(mat.shininess > 0.0);
    assert_eq!(scene.textures[0].width, 2);
    let image = scene.textures[0]
        .decode_rgba8(&Limits::TEST)
        .expect("PNG decodes");
    assert_eq!((image.width, image.height), (2, 2));
    assert_eq!(image.rgba.len(), 16);
    assert_eq!(&image.rgba[0..4], &[255, 0, 0, 255]);
    assert_eq!(scene.views.len(), 1);
    assert_eq!(scene.views[0].name, "CubeView");
    assert_eq!(scene.lights.len(), 1);
    assert_eq!(scene.lights[0].kind, 0);
    approx(scene.units, 0.001, 1e-12);
}

#[test]
fn twenty_four_byte_file_header_decodes() {
    let file = u3d(
        0x00,
        1.0,
        &[chain("Root", 0, &[group_node("Root", "", identity())])],
    );
    assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()), 24);
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("24-byte header");
    assert_eq!(scene.nodes.len(), 1);
}

#[test]
fn null_root_parent_is_the_world() {
    let scene = decode_u3d(&cube_file_variant(false, "<NULL>"), &Limits::TEST, None)
        .expect("cube with <NULL> root");
    let root = scene
        .nodes
        .iter()
        .find(|n| n.name == "CubeRoot")
        .expect("root node");
    assert_eq!(root.parent, None);
    assert_eq!(scene.triangle_count(), 12);
}

#[test]
fn node_chain_shading_modifier_overrides_resource() {
    let scene = decode_u3d(&cube_file_variant(true, ""), &Limits::TEST, None)
        .expect("cube with node shading");
    assert_eq!(scene.materials.len(), 1);
    let mat = &scene.materials[0];
    assert_eq!(mat.name, "CubeMat");
    assert!((mat.diffuse[0] - 0.8).abs() < 1e-6);
    assert!((mat.diffuse[1] - 0.8).abs() < 1e-6);
    assert!((mat.diffuse[2] - 0.8).abs() < 1e-6);
}

#[test]
fn declaration_without_crease_or_bones_decodes() {
    let positions = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let decl = compact_mesh_decl("TinyMesh", 1, 3, &[shading_desc(0, &[])]);
    let mesh_chain = chain(
        "TinyMesh",
        1,
        &[
            decl,
            shading_modifier("TinyMesh", 1, "TinyShader"),
            shader("TinyShader", "TinyMat", None),
            material("TinyMat"),
        ],
    );
    let model_chain = chain(
        "TinyNode",
        0,
        &[model_node("TinyNode", "", identity(), "TinyMesh", 3)],
    );
    let base = base_mesh(
        "TinyMesh",
        1,
        3,
        0,
        &positions,
        &[],
        &[(0, [0, 1, 2], [0, 0, 0])],
    );
    let file = u3d(0x0C, 1.0, &[mesh_chain, model_chain, base]);
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("compact declaration");
    assert_eq!(scene.triangle_count(), 1);
}

#[test]
fn unknown_resource_block_and_terminator_are_skipped() {
    let mut file = cube_file();
    // MotionResource (0xFFFFFF56): unknown to this decoder, skipped by size.
    file.extend_from_slice(&block(0xFFFF_FF56, vec![0x5A; 16]));
    file.extend_from_slice(&block(0, vec![1, 2, 3, 4]));
    file.extend_from_slice(b"junk after the terminator");
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("unknown block and terminator");
    assert_eq!(scene.triangle_count(), 12);
}

#[test]
fn compressed_progressive_mesh_decodes() {
    let file = tetra_file(2);
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("tetra decodes");
    assert_eq!(scene.triangle_count(), 3);
    assert!(scene.vertices.len() >= 9);
    assert_eq!(scene.parts.len(), 1);
    assert_eq!(
        scene.parts[0].topology,
        reader_3d::scene::Topology::Triangles
    );
    let min = scene.bounds.min;
    let max = scene.bounds.max;
    assert!(min.x <= 0.0 && min.y <= 0.0 && min.z <= 0.0);
    assert!(max.x >= 1.0 && max.y >= 1.0 && max.z >= 1.0);
}

#[test]
fn uncompressed_line_and_point_sets_decode() {
    let positions = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0]];
    let line_decl = primitive_decl(LINE_SET, "LineMesh", 1, 2, 0, 2);
    let line_chain = chain("LineMesh", 1, &[line_decl]);
    let line_node = chain(
        "LineNode",
        0,
        &[model_node("LineNode", "", identity(), "LineMesh", 3)],
    );
    let line_cont = block(
        LINE_CONT,
        line_or_point_cont("LineMesh", 0, 2, &positions, &[0, 1], true),
    );

    let point_decl = primitive_decl(POINT_SET, "PointMesh", 2, 2, 0, 2);
    let point_chain = chain("PointMesh", 1, &[point_decl]);
    let point_node = chain(
        "PointNode",
        0,
        &[model_node("PointNode", "", identity(), "PointMesh", 3)],
    );
    let point_cont = block(
        POINT_CONT,
        line_or_point_cont("PointMesh", 0, 2, &positions, &[1, 1], false),
    );

    let file = u3d(
        0x0C,
        1.0,
        &[
            line_chain,
            line_node,
            line_cont,
            point_chain,
            point_node,
            point_cont,
        ],
    );
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("line and point sets decode");
    assert_eq!(scene.line_indices.len(), 2);
    assert_eq!(scene.point_indices.len(), 2);
    assert!(
        scene
            .parts
            .iter()
            .any(|p| p.topology == reader_3d::scene::Topology::Lines)
    );
    assert!(
        scene
            .parts
            .iter()
            .any(|p| p.topology == reader_3d::scene::Topology::Points)
    );
    assert_eq!(scene.triangle_count(), 0);
}

/// A line set whose 20 lines carry distinct endpoint normals: the assembler keeps one
/// vertex per (position, normal), so a mesh of 21 positions assembles 40 vertices — over a
/// tight vertex budget, which the scene assembly must enforce for lines too.
fn line_set_vertex_bomb() -> Vec<u8> {
    const NAME: &str = "LineBomb";
    const UPDATES: u32 = 20;
    const POSITIONS: u32 = UPDATES + 1;
    let decl = primitive_decl(LINE_SET, NAME, UPDATES, POSITIONS, 0, POSITIONS);
    let mesh_chain = chain(NAME, 1, &[decl]);
    let model_chain = chain(
        "LineBombNode",
        0,
        &[model_node("LineBombNode", "", identity(), NAME, 3)],
    );

    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(NAME));
    data.extend_from_slice(&0u32.to_le_bytes()); // chain index
    data.extend_from_slice(&0u32.to_le_bytes()); // start
    data.extend_from_slice(&POSITIONS.to_le_bytes()); // end
    for curr in 0..POSITIONS {
        data.extend_from_slice(&0u32.to_le_bytes()); // split (position 0)
        data.push(0); // signs
        data.extend_from_slice(&1u32.to_le_bytes()); // dx
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        let normals: u32 = if curr == 0 { 1 } else { 2 };
        data.extend_from_slice(&normals.to_le_bytes());
        for k in 0..normals {
            data.push(0); // signs
            data.extend_from_slice(&1u32.to_le_bytes()); // dx
            data.extend_from_slice(&(curr * 2 + k + 1).to_le_bytes()); // dy: distinct
            data.extend_from_slice(&0u32.to_le_bytes());
        }
        let lines: u32 = if curr == 0 { 0 } else { 1 };
        data.extend_from_slice(&lines.to_le_bytes());
        for _ in 0..lines {
            data.extend_from_slice(&0u32.to_le_bytes()); // shading
            data.extend_from_slice(&0u32.to_le_bytes()); // first position
            data.extend_from_slice(&(curr * 2).to_le_bytes());
            data.extend_from_slice(&(curr * 2 + 1).to_le_bytes());
        }
    }
    u3d(
        0x0C,
        1.0,
        &[mesh_chain, model_chain, block(LINE_CONT, data)],
    )
}

#[test]
fn line_assembly_respects_the_vertex_budget() {
    let tight = Limits {
        max_vertices: 30,
        ..Limits::TEST
    };
    let err = decode_u3d(&line_set_vertex_bomb(), &tight, None)
        .expect_err("40 assembled vertices exceed a 30-vertex budget");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "vertex count"),
        "{err:?}"
    );
}

fn compressed_normals_file(first_normal_count: u32) -> Vec<u8> {
    let decl = mesh_decl(
        "NormMesh",
        false,
        1,
        3,
        3,
        0,
        0,
        0,
        &[shading_desc(0, &[])],
        0,
        3,
    );
    let mesh_chain = chain(
        "NormMesh",
        1,
        &[
            decl,
            shading_modifier("NormMesh", 1, "NormShader"),
            shader("NormShader", "NormMat", None),
            material("NormMat"),
        ],
    );
    let model_chain = chain(
        "NormNode",
        0,
        &[model_node("NormNode", "", identity(), "NormMesh", 3)],
    );

    let mut enc = Enc::new();
    // Update 0: first position, no faces and therefore no New Normal Info.
    enc.comp_u32(static_c(0), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 0);
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 0);
    enc.comp_u32(dyn_c(0x16), 0);
    enc.comp_u32(dyn_c(0x17), 0);

    // Update 1: second position, still no faces or normals.
    enc.comp_u32(static_c(1), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 0);
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 1);
    enc.comp_u32(dyn_c(0x16), 0);
    enc.comp_u32(dyn_c(0x17), 0);

    // Update 2: third position and one face; now New Normal Info is present
    // for positions 2, 1, 0 (higher indices first).
    enc.comp_u32(static_c(2), 0);
    enc.comp_u16(dyn_c(0x63), 0);
    enc.comp_u16(dyn_c(0x65), 0);
    enc.comp_u16(dyn_c(0x7B), 0);
    enc.comp_u32(dyn_c(0x01), 1);
    enc.comp_u32(dyn_c(0x41), 0);
    enc.comp_u8(dyn_c(0x02), 1);
    enc.comp_u8(dyn_c(0x03), 2);
    enc.comp_u32(static_c(2), 1);
    enc.comp_u8(dyn_c(0x14), 0);
    enc.comp_u32(dyn_c(0x15), 0);
    enc.comp_u32(dyn_c(0x16), 1);
    enc.comp_u32(dyn_c(0x17), 0);
    for (i, _) in [2u32, 1, 0].into_iter().enumerate() {
        enc.comp_u32(dyn_c(0x28), if i == 0 { first_normal_count } else { 1 }); // New Normal Count
        enc.comp_u8(dyn_c(0x29), 0); // signs: W positive
        enc.comp_u32(dyn_c(0x2A), 0);
        enc.comp_u32(dyn_c(0x2B), 0);
        enc.comp_u32(dyn_c(0x2C), 0);
        enc.comp_u32(dyn_c(0x2D), 0); // one face uses this position
    }
    let payload = enc.finish();
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes("NormMesh"));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&3u32.to_le_bytes());
    data.extend_from_slice(&payload);
    u3d(
        0x00,
        1.0,
        &[mesh_chain, model_chain, block(PROGRESSIVE, data)],
    )
}

#[test]
fn progressive_normals_are_absent_until_a_face_exists() {
    let file = compressed_normals_file(1);
    let scene = decode_u3d(&file, &Limits::TEST, None).expect("progressive normals");
    assert_eq!(scene.triangle_count(), 1);
    assert!(scene.vertices.len() >= 3);
    for v in &scene.vertices {
        let len =
            (v.normal[0] * v.normal[0] + v.normal[1] * v.normal[1] + v.normal[2] * v.normal[2])
                .sqrt();
        assert!((len - 1.0).abs() < 1e-5);
    }
}

#[test]
fn a_declared_new_normal_count_cannot_burn_unbounded_cpu() {
    // The first position with an incident face declares 100,000 predicted normals. The
    // selection is quadratic in that count, so the op budget must stop it before the
    // per-normal symbols that follow.
    let err = decode_u3d(&compressed_normals_file(100_000), &Limits::TEST, None)
        .expect_err("a huge new-normal count is a limit, not a burn");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "op budget"),
        "{err:?}"
    );
}

#[test]
fn arithmetic_vector_a_and_b() {
    // ECMA-363 Annex A vector A: static R=10, values 0,9,4,4,2,6.
    let a = [0x18, 0xD4, 0x0D, 0x02, 0x00, 0x00, 0x00];
    let mut dec = ArithmeticDecoder::new(&a, false, &Limits::TEST);
    let mut values = Vec::new();
    for _ in 0..6 {
        values.push(dec.read_compressed_u32(static_c(10)).unwrap());
    }
    assert_eq!(values, vec![0, 9, 4, 4, 2, 6]);

    // Vector B: dynamic context 1 with ReadCompressedU32 escapes, 5,5,5,7.
    let b = [
        0x05, 0x00, 0x00, 0x00, 0x27, 0xC2, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let mut dec = ArithmeticDecoder::new(&b, false, &Limits::TEST);
    let mut values = Vec::new();
    for _ in 0..4 {
        values.push(dec.read_compressed_u32(dyn_c(1)).unwrap());
    }
    assert_eq!(values, vec![5, 5, 5, 7]);
}

#[test]
fn camera_c2w_roundtrip_and_orbit() {
    let b = bounds();
    let cam = Camera::from_pose(
        Vec3::new(3.0, 4.0, 5.0),
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::Y,
        Projection::Perspective {
            fov_deg: 45.0,
            binding: OrthoBinding::Height,
        },
    );
    let c2w = cam.to_c2w();
    let mut back = Camera::from_c2w(&c2w, Some(cam.distance), &b);
    back.projection = cam.projection;
    let c2w2 = back.to_c2w();
    for i in 0..12 {
        approx(c2w[i], c2w2[i], 1e-9);
    }
    let target = back.target;
    let distance = back.distance;
    back.orbit(0.3, 0.2);
    approx(back.distance, distance, 1e-12);
    assert!((back.target - target).length() < 1e-9);
    let c2w3 = back.to_c2w();
    let mut again = Camera::from_c2w(&c2w3, Some(distance), &b);
    approx(again.distance, distance, 1e-9);
    again.zoom(2.0);
    approx(again.distance, distance / 2.0, 1e-9);
    let before = again.target;
    again.pan(10.0, -4.0, 800.0, 600.0);
    assert!((again.target - before).length() > 0.0);
}

#[test]
fn projection_near_far_and_ortho() {
    let b = bounds();
    let cam = Camera::from_pose(
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::ZERO,
        Vec3::Y,
        Projection::Perspective {
            fov_deg: 90.0,
            binding: OrthoBinding::Absolute,
        },
    );
    let (near, far) = cam.near_far(1.0, &b, Clipping::Auto);
    assert!(near > 0.0 && far > near);
    let p = cam.projection_matrix(1.0, &b);
    let near_pt = p.transform_point(Vec3::new(0.0, 0.0, near));
    let far_pt = p.transform_point(Vec3::new(0.0, 0.0, far));
    approx(near_pt.z / near, 0.0, 1e-6);
    approx(far_pt.z / far, 1.0, 1e-6);
    let ortho = Camera::from_pose(
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::ZERO,
        Vec3::Y,
        Projection::Orthographic { scale: 1.0 },
    );
    let (onear, ofar) = ortho.near_far(1.0, &b, Clipping::Auto);
    let op = ortho.projection_matrix(1.0, &b);
    approx(op.transform_point(Vec3::new(0.0, 0.0, onear)).z, 0.0, 1e-6);
    approx(op.transform_point(Vec3::new(0.0, 0.0, ofar)).z, 1.0, 1e-6);
}

#[test]
fn viewer_goto_and_overrides() {
    let file = cube_file();
    let scene = Arc::new(decode_u3d(&file, &Limits::TEST, None).expect("cube"));
    let cam = Camera::from_pose(
        Vec3::new(4.0, 3.0, 8.0),
        Vec3::ZERO,
        Vec3::Y,
        Projection::Perspective {
            fov_deg: 40.0,
            binding: OrthoBinding::Height,
        },
    );
    let mut first = ViewSpec::new("front");
    first.internal_name = Some("front-internal".into());
    first.c2w = Some(cam.to_c2w());
    first.co = Some(cam.distance);
    first.projection = cam.projection.into();
    let mut second = ViewSpec::new("top");
    second.c2w = Some([1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 8.0, 0.0]);
    second.co = Some(8.0);
    let third = ViewSpec::new("side");
    let views = vec![first, second, third];
    let mut viewer = Viewer3D::new(scene.clone(), views, Some(0));
    viewer.set_viewport(800.0, 600.0);
    assert_eq!(viewer.current_view(), Some(0));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Next), Some(1));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Next), Some(2));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Next), Some(0));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Prev), Some(2));
    assert_eq!(
        viewer.goto_3d_view(&GoTo3DViewTarget::Name("front-internal".into())),
        Some(0)
    );
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Index(99)), None);
    assert_eq!(viewer.current_view(), Some(0));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::First), Some(0));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Last), Some(2));
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Default), None);

    // A direct view leaves VA state; N/P then revert to the default.
    let mut direct = ViewSpec::new("inline");
    direct.c2w = Some(cam.to_c2w());
    direct.co = Some(cam.distance);
    let _ = viewer.goto_3d_view(&GoTo3DViewTarget::Direct(Box::new(direct)));
    assert_eq!(viewer.current_view(), None);
    assert_eq!(viewer.goto_3d_view(&GoTo3DViewTarget::Next), None);

    // /NA: opacity on the root is inherited by the model; visibility hides it.
    let mut overridden = ViewSpec::new("override");
    overridden.c2w = Some(cam.to_c2w());
    overridden.co = Some(cam.distance);
    overridden
        .node_overrides
        .push(NodeOverride::opacity("CubeRoot", 0.5));
    overridden
        .node_overrides
        .push(NodeOverride::visible("CubeNode", false));
    let _ = viewer.goto_3d_view(&GoTo3DViewTarget::Direct(Box::new(overridden)));
    let root = scene
        .nodes
        .iter()
        .position(|n| n.name == "CubeRoot")
        .unwrap() as u32;
    let model = scene
        .nodes
        .iter()
        .position(|n| n.name == "CubeNode")
        .unwrap() as u32;
    approx(f64::from(viewer.node_opacity(root).unwrap()), 0.5, 1e-6);
    approx(f64::from(viewer.node_opacity(model).unwrap()), 0.5, 1e-6);
    assert_eq!(viewer.node_visible(model), Some(false));
    assert!(viewer.draw_batches().is_empty());

    // M23: hiding a parent node propagates to its children even when children are authored visible.
    let mut parent_hidden = ViewSpec::new("parent_hidden");
    parent_hidden.c2w = Some(cam.to_c2w());
    parent_hidden.co = Some(cam.distance);
    parent_hidden
        .node_overrides
        .push(NodeOverride::visible("CubeRoot", false));
    let _ = viewer.goto_3d_view(&GoTo3DViewTarget::Direct(Box::new(parent_hidden)));
    assert_eq!(viewer.node_visible(root), Some(false));
    assert_eq!(viewer.node_visible(model), Some(false));
    assert!(viewer.draw_batches().is_empty());

    // /NA also replaces the local transform; the model inherits the root's new
    // world placement.
    let mut moved = ViewSpec::new("moved");
    moved.c2w = Some(cam.to_c2w());
    moved.co = Some(cam.distance);
    moved.node_overrides.push(NodeOverride {
        name: "CubeRoot".into(),
        visible: None,
        opacity: None,
        matrix: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 5.0, 0.0, 0.0]),
    });
    let _ = viewer.goto_3d_view(&GoTo3DViewTarget::Direct(Box::new(moved)));
    let world = viewer.node_world(model).expect("model world");
    approx(world.translation_of().x, 5.0, 1e-9);

    viewer.reset();
    viewer.set_render_mode(RenderMode::Wireframe);
    viewer.set_lighting(LightingScheme::Cad);
    viewer.add_cross_section(CrossSection::new(Vec3::ZERO, Vec3::X));
    let uniforms = viewer.frame_uniforms();
    assert_eq!(uniforms.clip_count, 1);
    assert_eq!(uniforms.light_count, 4);
    let batches = viewer.draw_batches();
    assert!(!batches.is_empty());
    assert!(batches.iter().all(|b| b.opacity > 0.0));
    viewer.orbit(0.2, 0.1);
    viewer.pan(5.0, 5.0);
    viewer.zoom(1.1);
    let _ = viewer.frame_uniforms();
}

#[test]
fn malformed_inputs_are_errors_not_panics() {
    assert!(decode_u3d(&[], &Limits::TEST, None).is_err());
    assert!(decode_u3d(&[0x55, 0x33, 0x44, 0x00], &Limits::TEST, None).is_err());
    assert!(decode_u3d(b"PRC\0\0\0", &Limits::TEST, None).is_err());
    let mut bad = cube_file();
    bad[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    assert!(decode_u3d(&bad, &Limits::TEST, None).is_err());
    // Truncated after the header.
    let file = cube_file();
    assert!(decode_u3d(&file[..30], &Limits::TEST, None).is_err());
    // A compressed progressive block with an implausible new-face count.
    assert!(decode_u3d(&tetra_file(100), &Limits::TEST, None).is_err());
    // A truncated arithmetic block and a corrupted one never panic.
    let tetra = tetra_file(2);
    assert!(decode_u3d(&tetra[..tetra.len() - 8], &Limits::TEST, None).is_err());
    let mut corrupt = tetra.clone();
    let at = corrupt.len().saturating_sub(24);
    for b in &mut corrupt[at..] {
        *b = 0xFF;
    }
    let _ = decode_u3d(&corrupt, &Limits::TEST, None);
    // A tight vertex limit rejects the cube rather than allocating for it.
    let tight = Limits {
        max_vertices: 8,
        ..Limits::TEST
    };
    assert!(decode_u3d(&file, &tight, None).is_err());
    // A texture declaration over the dimension cap.
    let blocks = vec![chain(
        "TexOnly",
        2,
        &[texture_decl("Huge", 100_000, 100_000, 0x0F, 0)],
    )];
    let huge = u3d(0x0C, 1.0, &blocks);
    assert!(decode_u3d(&huge, &Limits::TEST, None).is_err());
}

#[test]
fn node_cycle_is_rejected() {
    let a = group_node("A", "B", identity());
    let b = group_node("B", "A", identity());
    let file = u3d(0x0C, 1.0, &[chain("A", 0, &[a]), chain("B", 0, &[b])]);
    let err = decode_u3d(&file, &Limits::TEST, None).unwrap_err();
    assert!(matches!(err, reader_3d::Error::Invalid(_)));
}

#[test]
fn non_finite_transforms_and_positions_are_rejected() {
    let mut m = identity();
    m[0] = f32::NAN;
    let node = group_node("Bad", "", m);
    let file = u3d(0x0C, 1.0, &[chain("Bad", 0, &[node])]);
    assert!(decode_u3d(&file, &Limits::TEST, None).is_err());

    let decl = mesh_decl(
        "BadMesh",
        true,
        1,
        3,
        0,
        0,
        0,
        0,
        &[shading_desc(0, &[])],
        3,
        3,
    );
    let positions = [[f32::INFINITY, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let base = base_mesh(
        "BadMesh",
        1,
        3,
        0,
        &positions,
        &[],
        &[(0, [0, 1, 2], [0, 1, 2])],
    );
    let model = model_node("BadMeshNode", "", identity(), "BadMesh", 3);
    let file = u3d(
        0x0C,
        1.0,
        &[
            chain("BadMesh", 1, &[decl]),
            chain("BadMeshNode", 0, &[model]),
            block(BASE, base),
        ],
    );
    assert!(decode_u3d(&file, &Limits::TEST, None).is_err());
}

#[test]
fn lighting_and_render_modes_cover_the_tables() {
    let schemes = [
        LightingScheme::Artwork,
        LightingScheme::None,
        LightingScheme::White,
        LightingScheme::Day,
        LightingScheme::Night,
        LightingScheme::Hard,
        LightingScheme::Primary,
        LightingScheme::Blue,
        LightingScheme::Red,
        LightingScheme::Cube,
        LightingScheme::Cad,
        LightingScheme::Headlamp,
    ];
    assert_eq!(schemes.len(), 12);
    assert_eq!(LightingScheme::Cube.resolve().lights.len(), 6);
    assert_eq!(LightingScheme::Cad.resolve().lights.len(), 4);
    assert_eq!(LightingScheme::Headlamp.resolve().lights.len(), 1);
    assert!(LightingScheme::Artwork.resolve().from_artwork);
    assert!(LightingScheme::None.resolve().lights.is_empty());
    for s in schemes {
        let r = s.resolve();
        for light in &r.lights {
            if !light.camera_attached {
                approx(light.direction.length(), 1.0, 1e-9);
            }
        }
    }
    let modes = [
        "Solid",
        "SolidWireframe",
        "Transparent",
        "TransparentWireframe",
        "BoundingBox",
        "TransparentBoundingBox",
        "TransparentBoundingBoxOutline",
        "Wireframe",
        "ShadedWireframe",
        "HiddenWireframe",
        "Vertices",
        "ShadedVertices",
        "Illustration",
        "SolidOutline",
        "ShadedIllustration",
    ];
    assert_eq!(modes.len(), 15);
    for name in modes {
        assert!(RenderMode::from_name(name).is_some(), "{name}");
    }
    assert!(RenderMode::Wireframe.edges());
    assert!(!RenderMode::Wireframe.faces());
    assert!(RenderMode::Vertices.points());
    assert!(RenderMode::Transparent.transparent());
}

#[test]
fn cross_section_clips_a_triangle() {
    let section = CrossSection::new(Vec3::ZERO, Vec3::X);
    let tri = [
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(-1.0, 1.0, 0.0),
        Vec3::new(-1.0, -1.0, 0.0),
    ];
    let clipped = reader_3d::clip::clip_triangle_all(&[section], tri).expect("clipped");
    assert!(clipped.as_slice().iter().all(|p| p.x <= 1e-9));
    for section in [
        CrossSection::from_orientation(Vec3::ZERO, [None, Some(-30.0), Some(30.0)]).unwrap(),
        CrossSection::from_orientation(Vec3::ZERO, [Some(0.0), None, Some(45.0)]).unwrap(),
    ] {
        let _ = section.plane_vec4();
    }
    assert!(
        CrossSection::from_orientation(Vec3::ZERO, [Some(1.0), Some(2.0), Some(3.0)]).is_none()
    );
}

#[test]
fn quaternion_from_matrix_and_inverse() {
    let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 3.0), 0.7);
    let m = q.to_mat3();
    let q2 = Quat::from_mat3(m).expect("rotation");
    let v = Vec3::new(0.3, -0.4, 0.5);
    assert!((q.rotate_vec3(v) - q2.rotate_vec3(v)).length() < 1e-9);
    let t = Mat3::from_axis_angle(Vec3::X, 0.4);
    let inv = t.inverse_transpose().unwrap();
    let id = t.mul(inv.transpose());
    for c in 0..3 {
        for r in 0..3 {
            approx(id.get(r, c), if r == c { 1.0 } else { 0.0 }, 1e-9);
        }
    }
    let m = Mat4::from_trs(Vec3::new(1.0, 2.0, 3.0), q, Vec3::new(2.0, 3.0, 0.5));
    let inv = m.inverse_affine().expect("affine inverse");
    let id = m.mul(&inv);
    for c in 0..4 {
        for r in 0..4 {
            approx(id.get(r, c), if r == c { 1.0 } else { 0.0 }, 1e-9);
        }
    }
    let rigid = Mat4::from_trs(Vec3::new(1.0, 2.0, 3.0), q, Vec3::new(1.0, 1.0, 1.0));
    let rigid_inv = rigid.inverse_rigid().expect("rigid inverse");
    let id = rigid.mul(&rigid_inv);
    for c in 0..4 {
        for r in 0..4 {
            approx(id.get(r, c), if r == c { 1.0 } else { 0.0 }, 1e-9);
        }
    }
}

// --- PRC synthetic fixtures ------------------------------------------------

use reader_3d::prc::decode_prc;
use reader_3d::raster::{PixelFormat, rasterize, rasterize_rgba};

struct PrcBits {
    data: Vec<u8>,
    bit: usize,
}

impl PrcBits {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            bit: 0,
        }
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

    fn f32(&mut self, value: f32) {
        let bits = value.to_bits();
        for i in 0..4 {
            self.bits((bits >> (8 * i)) & 0xFF, 8);
        }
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

    fn double(&mut self, value: f64) {
        if value == 0.0 {
            self.bits(0b01, 2);
            return;
        }
        if value == 1.0 {
            self.bits(0b0000, 4);
            self.put(false);
            return;
        }
        let code = if value == 2.0 {
            (0b11011, 5)
        } else if value == 0.5 {
            (0b1000, 4)
        } else if value == -1.0 {
            (0b10011, 5)
        } else {
            panic!("test fixture double");
        };
        self.bits(code.0, code.1);
        self.put(value < 0.0);
        self.put(false);
    }

    fn nan(&mut self) {
        self.bits(0b001101000111010011000, 21);
        self.put(false);
        self.put(true);
        self.bits(0, 4);
        self.put(true);
        self.bits(0, 8);
        self.put(false);
        self.bits(0, 3);
    }

    fn finish(self) -> Vec<u8> {
        self.data
    }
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

fn prc_tree_fixture(part_count: u32) -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(304);
    prc_base(&mut b, "tree", false, [0; 3]);
    b.u32(part_count);
    for index in 0..part_count {
        b.u32(311);
        prc_base(&mut b, "part", true, [0, 0, index + 10]);
        prc_graphics(&mut b, false, 1);
        for _ in 0..6 {
            b.double(0.0);
        }
        b.u32(1);
        b.u32(237);
        prc_base(&mut b, "mesh", true, [0, 0, index + 20]);
        prc_graphics(&mut b, true, 1);
        b.u32(0);
        b.u32(index + 1);
        b.put(true);
        b.u32(0);
        b.u32(0);
        b.u32(0);
        b.u32(0);
        b.u32(0);
        b.u32(0);
        b.u32(0);
    }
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

fn prc_tess_fixture(triangles: u32) -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    let points = if triangles == 1 { 3 } else { 4 };
    b.u32(points * 3);
    for (x, y, z) in [
        (0.0, 0.0, 0.0),
        (1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0),
        (0.0, 0.0, 1.0),
    ]
    .into_iter()
    .take(points as usize)
    {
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
    b.u32(triangles * 3);
    for index in 0..triangles * 3 {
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
    b.u32(triangles);
    b.u32(0);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.finish()
}

fn prc_model_fixture(uuid: [u32; 4]) -> Vec<u8> {
    prc_model_fixture_root(uuid, 1)
}

fn prc_model_fixture_root(uuid: [u32; 4], root_index: u32) -> Vec<u8> {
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

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn prc_file(globals: &[u8], tree: &[u8], tess: &[u8], model: &[u8]) -> Vec<u8> {
    prc_file_encoded(
        &prc_zlib_stored(globals),
        &prc_zlib_stored(tree),
        &prc_zlib_stored(tess),
        &prc_zlib_stored(model),
    )
}

fn prc_file_encoded(globals: &[u8], tree: &[u8], tess: &[u8], model: &[u8]) -> Vec<u8> {
    let uuid = [1u32, 2, 3, 4];
    let app = [0u32; 4];
    let mut out = vec![0u8; 107];
    out[0..3].copy_from_slice(b"PRC");
    put_u32(&mut out, 3, 8137);
    put_u32(&mut out, 7, 8137);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut out, 11 + i * 4, *word);
    }
    for (i, word) in app.iter().enumerate() {
        put_u32(&mut out, 27 + i * 4, *word);
    }
    put_u32(&mut out, 43, 1);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut out, 47 + i * 4, *word);
    }
    put_u32(&mut out, 63, 0);
    put_u32(&mut out, 67, 6);

    let mut header = vec![0u8; 47];
    header[0..3].copy_from_slice(b"PRC");
    put_u32(&mut header, 3, 8137);
    put_u32(&mut header, 7, 8137);
    for (i, word) in uuid.iter().enumerate() {
        put_u32(&mut header, 11 + i * 4, *word);
    }
    for (i, word) in app.iter().enumerate() {
        put_u32(&mut header, 27 + i * 4, *word);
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

fn prc_triangle_file() -> Vec<u8> {
    prc_file(
        &prc_globals_fixture(),
        &prc_tree_fixture(1),
        &prc_tess_fixture(1),
        &prc_model_fixture([1, 2, 3, 4]),
    )
}

#[test]
fn prc_synthetic_triangle_decodes_and_rasterises() {
    let file = prc_triangle_file();
    let scene = decode_prc(&file, &Limits::TEST, None).expect("PRC triangle decodes");
    assert_eq!(scene.triangle_count(), 1);
    assert_eq!(scene.parts.len(), 1);
    assert_eq!(scene.materials.len(), 1);
    assert_eq!(scene.nodes.len(), 1);

    let scene = std::sync::Arc::new(scene);
    let mut viewer = Viewer3D::new(scene, Vec::new(), None);
    let (rgba, stats) = rasterize_rgba(&mut viewer, 64, 64, None).expect("PRC raster");
    assert!(stats.covered_pixels > 0, "PRC triangle covers pixels");
    assert_eq!(stats.non_finite_depth, 0);
    assert_eq!(rgba.len(), 64 * 64 * 4);
}

#[test]
fn prc_dispatch_by_magic() {
    let file = prc_triangle_file();
    let scene = reader_3d::decode(&file, &Limits::TEST, None).expect("PRC dispatch");
    assert_eq!(scene.triangle_count(), 1);
    let cube = cube_file();
    let scene = reader_3d::decode(&cube, &Limits::TEST, None).expect("U3D dispatch");
    assert!(scene.triangle_count() > 0);
}

#[test]
fn prc_formats_and_cancellation() {
    let file = prc_triangle_file();
    let scene = decode_prc(&file, &Limits::TEST, None).expect("PRC");
    let scene = std::sync::Arc::new(scene);
    let mut viewer = Viewer3D::new(scene.clone(), Vec::new(), None);
    let mut out = vec![0u8; 32 * 32 * 4];
    let stats = rasterize(
        &mut viewer,
        32,
        32,
        PixelFormat::Rgbx8,
        &mut out,
        32 * 4,
        None,
    )
    .expect("RGBX");
    assert!(stats.covered_pixels > 0);
    let stats = rasterize(
        &mut viewer,
        32,
        32,
        PixelFormat::Bgrx8,
        &mut out,
        32 * 4,
        None,
    )
    .expect("BGRX");
    assert!(stats.covered_pixels > 0);
    let cancel = || true;
    let result = rasterize_rgba(&mut viewer, 32, 32, Some(&cancel));
    assert!(matches!(result, Err(reader_3d::Error::Cancelled)));
}

#[test]
fn software_rasterizer_covers_modes_formats_and_background() {
    let scene = std::sync::Arc::new(
        decode_u3d(&cube_file(), &Limits::TEST, None).expect("cube for raster"),
    );
    let modes = [
        RenderMode::Solid,
        RenderMode::SolidWireframe,
        RenderMode::Transparent,
        RenderMode::TransparentWireframe,
        RenderMode::BoundingBox,
        RenderMode::TransparentBoundingBox,
        RenderMode::TransparentBoundingBoxOutline,
        RenderMode::Wireframe,
        RenderMode::ShadedWireframe,
        RenderMode::HiddenWireframe,
        RenderMode::Vertices,
        RenderMode::ShadedVertices,
        RenderMode::Illustration,
        RenderMode::SolidOutline,
        RenderMode::ShadedIllustration,
    ];
    for mode in modes {
        let mut viewer = Viewer3D::new(scene.clone(), Vec::new(), None);
        viewer.set_render_mode(mode);
        let (_, stats) = rasterize_rgba(&mut viewer, 96, 96, None)
            .unwrap_or_else(|error| panic!("mode {mode:?}: {error}"));
        assert_eq!(stats.non_finite_depth, 0, "mode {mode:?}");
        assert!(stats.width == 96 && stats.height == 96);
        if !matches!(mode, RenderMode::Vertices | RenderMode::ShadedVertices) {
            assert!(stats.covered_pixels > 0, "mode {mode:?} covered nothing");
        }
    }

    let mut viewer = Viewer3D::new(scene.clone(), Vec::new(), None);
    let mut first = None;
    for format in [PixelFormat::Rgba8, PixelFormat::Rgbx8, PixelFormat::Bgrx8] {
        let mut out = vec![0u8; 96 * 96 * 4];
        let stats =
            rasterize(&mut viewer, 96, 96, format, &mut out, 96 * 4, None).expect("format render");
        assert!(stats.covered_pixels > 0);
        assert_ne!(stats.hash, 0);
        if format == PixelFormat::Rgba8 {
            let mut again = vec![0u8; 96 * 96 * 4];
            let repeat = rasterize(&mut viewer, 96, 96, format, &mut again, 96 * 4, None)
                .expect("repeat render");
            assert_eq!(stats.hash, repeat.hash, "render is deterministic");
            assert_eq!(out, again);
            first = Some(stats.hash);
        }
    }
    assert!(first.is_some());

    let mut transparent = Viewer3D::new(scene.clone(), Vec::new(), None);
    transparent.set_background_alpha(0.0);
    let (rgba, _) = rasterize_rgba(&mut transparent, 48, 48, None).expect("transparent bg");
    assert_eq!(rgba[3], 0, "background is transparent over paper");

    let mut clipped = Viewer3D::new(scene.clone(), Vec::new(), None);
    let (_, full) = rasterize_rgba(&mut clipped, 96, 96, None).expect("full");
    clipped.set_cross_sections(vec![CrossSection::new(Vec3::new(0.5, 0.0, 0.0), Vec3::X)]);
    let (_, cut) = rasterize_rgba(&mut clipped, 96, 96, None).expect("cut");
    assert!(cut.covered_pixels > 0, "a cross section leaves geometry");
    assert!(
        cut.covered_pixels <= full.covered_pixels,
        "a cross section never adds pixels"
    );
    clipped.set_cross_sections(vec![CrossSection::new(Vec3::new(-1.5, 0.0, 0.0), Vec3::X)]);
    let (_, empty) = rasterize_rgba(&mut clipped, 96, 96, None).expect("empty cut");
    assert_eq!(
        empty.covered_pixels, 0,
        "a section past the scene removes it"
    );

    let mut small = [0u8; 16];
    assert!(rasterize(&mut clipped, 8, 8, PixelFormat::Rgba8, &mut small, 16, None).is_err());
    assert!(rasterize_rgba(&mut clipped, 0, 8, None).is_err());
    assert!(rasterize_rgba(&mut clipped, 4097, 1, None).is_err());
}

fn prc_product(
    b: &mut PrcBits,
    index: u32,
    part: u32,
    prototype: u32,
    sons: &[u32],
    translation: Option<f64>,
) {
    b.u32(310);
    prc_base(b, "prod", true, [0, 0, 30 + index]);
    prc_graphics(b, true, 1);
    b.u32(part);
    b.u32(prototype);
    if prototype != 0 {
        b.put(true);
    }
    b.u32(0);
    b.u32(sons.len() as u32);
    for son in sons {
        b.u32(*son);
    }
    b.bits(0, 8);
    b.put(false);
    b.double(1.0);
    b.bits(0, 8);
    b.i32(0);
    b.put(translation.is_some());
    if let Some(x) = translation {
        b.u32(207);
        for i in 0..16 {
            b.double(match i {
                0 | 5 | 10 | 15 => 1.0,
                12 => x,
                _ => 0.0,
            });
        }
    }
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
}

fn prc_part(b: &mut PrcBits, index: u32, ri: u32, tess: u32) {
    b.u32(311);
    prc_base(b, "part", true, [0, 0, index + 10]);
    prc_graphics(b, false, 1);
    for _ in 0..6 {
        b.double(0.0);
    }
    b.u32(1);
    b.u32(ri);
    prc_base(b, "mesh", true, [0, 0, index + 20]);
    prc_graphics(b, true, 1);
    b.u32(0);
    b.u32(tess);
    match ri {
        232 => {
            b.put(true);
            b.u32(1);
            b.u32(1);
            b.put(true);
        }
        237 => b.put(true),
        _ => {}
    }
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
}

fn prc_tree_from(
    parts: &[(u32, u32)],
    products: &[(u32, u32, &[u32], Option<f64>)],
    root: u32,
) -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(304);
    prc_base(&mut b, "tree", false, [0; 3]);
    b.u32(parts.len() as u32);
    for (index, (ri, tess)) in parts.iter().enumerate() {
        prc_part(&mut b, index as u32, *ri, *tess);
    }
    b.u32(products.len() as u32);
    for (index, (part, prototype, sons, translation)) in products.iter().enumerate() {
        prc_product(&mut b, index as u32, *part, *prototype, sons, *translation);
    }
    b.u32(302);
    prc_same_base(&mut b);
    b.u32(products.len() as u32 + 1);
    b.u32(root);
    b.u32(0);
    b.put(false);
    b.finish()
}

fn prc_tess_groups_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    b.u32(15);
    for (x, y, z) in [
        (0.0, 0.0, 0.0),
        (1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0),
        (1.0, 1.0, 0.0),
        (2.0, 0.0, 0.0),
    ] {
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
    b.u32(8);
    for value in [0, 3, 6, 9, 3, 6, 9, 12] {
        b.u32(value);
    }
    b.u32(1);
    b.u32(174);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0x0004 | 0x0008);
    b.u32(0);
    b.u32(4);
    b.u32(1);
    b.u32(4);
    b.u32(1);
    b.u32(4);
    b.u32(0);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.finish()
}

fn prc_tess_wire_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(175);
    b.put(false);
    b.u32(12);
    for (x, y, z) in [
        (0.0, 0.0, 0.0),
        (1.0, 0.0, 0.0),
        (1.0, 1.0, 0.0),
        (0.0, 1.0, 0.0),
    ] {
        b.double(x);
        b.double(y);
        b.double(z);
    }
    b.u32(5);
    b.u32(0x1000_0004);
    for index in [0, 3, 6, 9] {
        b.u32(index);
    }
    b.put(false);
    b.u32(0);
    b.finish()
}

fn prc_tess_compressed_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(173);
    b.put(false);
    b.put(true);
    b.double(1.0);
    for _ in 0..3 {
        b.f32(0.0);
    }
    b.put(false);
    b.u32(9);
    for width in [1u32, 1, 1, 2, 1, 1, 1, 2, 1] {
        b.bits(width, 6);
    }
    for (width, value) in [
        (1, 0),
        (1, 0),
        (1, 0),
        (2, 1),
        (1, 0),
        (1, 0),
        (1, 0),
        (2, 1),
        (1, 0),
    ] {
        b.put(false);
        if width > 1 {
            b.bits(value, width - 1);
        }
    }
    b.put(false);
    b.u32(1);
    b.bits(0, 2);
    b.put(false);
    b.u32(1);
    b.bits(1, 6);
    b.put(false);
    b.u32(3);
    b.put(false);
    b.put(false);
    b.put(false);
    b.u32(3);
    for width in [1u32, 0, 0] {
        b.bits(width, 6);
    }
    for _ in 0..3 {
        b.put(false);
    }
    b.put(true);
    b.put(false);
    b.double(1.0);
    b.bits(0, 8);
    b.put(false);
    b.put(false);
    b.put(false);
    b.u32(0);
    b.put(true);
    b.put(false);
    b.u32(0);
    b.finish()
}

fn prc_tess_nan_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    b.u32(3);
    b.nan();
    b.double(0.0);
    b.double(0.0);
    b.put(true);
    b.put(false);
    b.put(true);
    b.bits(0, 8);
    b.double(1.0);
    b.u32(0);
    b.u32(0);
    b.u32(3);
    for index in [0, 3, 6] {
        b.u32(index);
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

fn prc_tess_empty() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(0);
    b.u32(0);
    b.finish()
}

#[test]
fn prc_fan_strip_and_wire_tessellations() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[(0x00ED, 1)], &[(1, 0, &[], None)], 1),
        &prc_tess_groups_fixture(),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("fan and strip");
    assert_eq!(scene.triangle_count(), 4);

    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[(0x00EE, 1)], &[(1, 0, &[], None)], 1),
        &prc_tess_wire_fixture(),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("wire");
    assert_eq!(scene.line_indices.len() / 2, 4);
}

#[test]
fn prc_compressed_tessellation_seed() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[(0x00ED, 1)], &[(1, 0, &[], None)], 1),
        &prc_tess_compressed_fixture(),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("compressed tess");
    assert_eq!(scene.triangle_count(), 1);
    assert!(
        scene
            .vertices
            .iter()
            .all(|v| v.pos.iter().all(|n| n.is_finite()))
    );
}

#[test]
fn prc_hierarchy_and_transform() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(
            &[(0x00ED, 1)],
            &[(1, 0, &[], None), (0, 0, &[0], Some(2.0))],
            2,
        ),
        &prc_tess_fixture(1),
        &prc_model_fixture_root([1, 2, 3, 4], 2),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("hierarchy");
    assert_eq!(scene.nodes.len(), 2);
    assert_eq!(scene.nodes[1].parent, Some(0));
    assert_eq!(scene.nodes[1].world.translation_of().x, 2.0);
}

#[test]
fn prc_brep_without_tessellation_warns() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[(232, 0)], &[(1, 0, &[], None)], 1),
        &prc_tess_empty(),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("B-rep scene");
    assert_eq!(scene.triangle_count(), 0);
    assert!(
        scene
            .warnings
            .iter()
            .any(|warning| warning.contains("B-rep"))
    );
}

#[test]
fn prc_nan_coordinate_is_clean_error() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[(0x00ED, 1)], &[(1, 0, &[], None)], 1),
        &prc_tess_nan_fixture(),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    assert!(decode_prc(&file, &Limits::TEST, None).is_err());
}

fn prc_bomb_globals() -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&vec![0u8; 9 << 20]).expect("compress");
    encoder.finish().expect("finish")
}

#[test]
fn prc_adversarial_containers_are_errors() {
    let brute = prc_file_encoded(
        &prc_bomb_globals(),
        &prc_zlib_stored(&prc_tree_fixture(1)),
        &prc_zlib_stored(&prc_tess_fixture(1)),
        &prc_zlib_stored(&prc_model_fixture([1, 2, 3, 4])),
    );
    assert!(matches!(
        decode_prc(&brute, &Limits::TEST, None),
        Err(reader_3d::Error::Limit(_))
    ));

    let limits = Limits {
        max_inflated: 1 << 20,
        max_inflate_ratio: 1,
        ..Limits::TEST
    };
    assert!(matches!(
        decode_prc(&brute, &limits, None),
        Err(reader_3d::Error::Limit(_))
    ));

    let good = prc_triangle_file();
    let mut bad = good.clone();
    put_u32(&mut bad, 75, 0xFFFF_FFF0);
    assert!(decode_prc(&bad, &Limits::TEST, None).is_err());

    let mut bad = good.clone();
    put_u32(&mut bad, 79, 120);
    assert!(decode_prc(&bad, &Limits::TEST, None).is_err());

    let mut bad = good.clone();
    put_u32(&mut bad, 99, good.len() as u32 + 100);
    assert!(decode_prc(&bad, &Limits::TEST, None).is_err());

    assert!(decode_prc(&good[..30], &Limits::TEST, None).is_err());
    assert!(decode_prc(&good[..80], &Limits::TEST, None).is_err());

    let mut huge_tree = PrcBits::new();
    huge_tree.u32(304);
    prc_base(&mut huge_tree, "tree", false, [0; 3]);
    huge_tree.u32(0xFFFF_FFFF);
    let huge = prc_file(
        &prc_globals_fixture(),
        &huge_tree.finish(),
        &prc_tess_fixture(1),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    assert!(matches!(
        decode_prc(&huge, &Limits::TEST, None),
        Err(reader_3d::Error::Limit(_))
    ));
}

#[test]
fn prc_prototype_cycle_is_rejected() {
    let file = prc_file(
        &prc_globals_fixture(),
        &prc_tree_from(&[], &[(0, 2, &[], None), (0, 1, &[], None)], 1),
        &prc_tess_fixture(1),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    assert!(matches!(
        decode_prc(&file, &Limits::TEST, None),
        Err(reader_3d::Error::Invalid(_))
    ));
}

#[test]
fn prc_prc_mesh_renders_in_wire_and_transparent() {
    let file = prc_triangle_file();
    let scene = std::sync::Arc::new(decode_prc(&file, &Limits::TEST, None).expect("PRC"));
    for mode in [
        RenderMode::Solid,
        RenderMode::Wireframe,
        RenderMode::SolidWireframe,
        RenderMode::Transparent,
        RenderMode::BoundingBox,
        RenderMode::Illustration,
        RenderMode::HiddenWireframe,
    ] {
        let mut viewer = Viewer3D::new(scene.clone(), Vec::new(), None);
        viewer.set_render_mode(mode);
        let (_, stats) = rasterize_rgba(&mut viewer, 64, 64, None).expect("PRC mode");
        assert_eq!(stats.non_finite_depth, 0);
        assert!(stats.covered_pixels > 0, "mode {mode:?}");
    }
}

fn prc_part_with_view(b: &mut PrcBits, index: u32) {
    b.u32(311);
    prc_base(b, "part", true, [0, 0, index + 10]);
    prc_graphics(b, false, 1);
    for _ in 0..6 {
        b.double(0.0);
    }
    b.u32(1);
    b.u32(237);
    prc_base(b, "mesh", true, [0, 0, index + 20]);
    prc_graphics(b, true, 1);
    b.u32(0);
    b.u32(1);
    b.put(true);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(1);
    b.u32(501);
    prc_base(b, "view", true, [0, 0, 90]);
    prc_graphics(b, true, 1);
    b.u32(0);
    b.u32(86);
    b.put(false);
    b.u32(0);
    b.u32(207);
    for i in 0..16 {
        b.double(if i == 0 || i == 5 || i == 10 || i == 15 {
            1.0
        } else {
            0.0
        });
    }
    b.put(false);
    for _ in 0..12 {
        b.double(0.0);
    }
    b.put(false);
    b.put(false);
    b.put(false);
    b.put(false);
    b.u32(0);
    b.u32(0);
    b.u32(0);
    b.u32(0);
}

#[test]
fn prc_embedded_view_is_consumed() {
    let mut tree = PrcBits::new();
    tree.u32(304);
    prc_base(&mut tree, "tree", false, [0; 3]);
    tree.u32(1);
    prc_part_with_view(&mut tree, 0);
    tree.u32(1);
    prc_product(&mut tree, 0, 1, 0, &[], None);
    tree.u32(302);
    prc_same_base(&mut tree);
    tree.u32(2);
    tree.u32(1);
    tree.u32(0);
    tree.put(false);
    let file = prc_file(
        &prc_globals_fixture(),
        &tree.finish(),
        &prc_tess_fixture(1),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("embedded view");
    assert_eq!(scene.triangle_count(), 1);
}

fn prc_globals_epix_like() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(0);
    b.u32(303);
    b.u32(1);
    b.u32(201);
    b.put(false);
    b.string("__PRC_RESERVED_ATTRIBUTE_PRCInternalVersion");
    b.u32(1);
    b.put(false);
    b.string("");
    b.u32(1);
    b.i32(8137);
    b.put(true);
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
    b.u32(1);
    b.u32(240);
    prc_base(&mut b, "cs", true, [0, 0, 3]);
    prc_graphics(&mut b, true, 1);
    b.u32(0);
    b.u32(0);
    b.u32(207);
    for i in 0..16 {
        b.double(if i == 0 || i == 5 || i == 10 || i == 15 {
            1.0
        } else {
            0.0
        });
    }
    b.u32(0);
    b.u32(0);
    b.finish()
}

#[test]
fn prc_epix_like_globals_attribute_and_coordinate_system() {
    let file = prc_file(
        &prc_globals_epix_like(),
        &prc_tree_from(&[(0x00ED, 1)], &[(1, 0, &[], None)], 1),
        &prc_tess_fixture(1),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let scene = decode_prc(&file, &Limits::TEST, None).expect("epix-like globals");
    assert_eq!(scene.triangle_count(), 1);
}

#[test]
fn camera_screen_right_is_physical_right() {
    let cam = Camera::from_pose(
        Vec3::new(0.0, 0.0, 5.0),
        Vec3::ZERO,
        Vec3::Y,
        Projection::fit_default(),
    );
    let c2w = cam.to_c2w();
    approx(c2w[0], 1.0, 1e-9);
    approx(c2w[1], 0.0, 1e-9);
    approx(c2w[2], 0.0, 1e-9);
    let (_, right_ray) = cam.ray(600.0, 300.0, 800.0, 600.0);
    assert!(
        right_ray.x > 0.0,
        "screen right must be world +X for eye +Z"
    );

    let bounds = Bounds::from_aabb(Aabb::new(
        Vec3::new(-1.0, -1.0, -1.0),
        Vec3::new(1.0, 1.0, 1.0),
    ));
    let fitted = Camera::fit(&bounds, Projection::fit_default());
    let physical = fitted.forward().cross(fitted.up());
    let right = Vec3::new(fitted.to_c2w()[0], fitted.to_c2w()[1], fitted.to_c2w()[2]);
    assert!(
        right.dot(physical) > 0.99,
        "fitted camera right must be forward x up"
    );
    assert!(fitted.mirror_x);
}

#[test]
fn lit_cube_has_more_than_one_shade() {
    let scene = std::sync::Arc::new(decode_u3d(&cube_file(), &Limits::TEST, None).expect("cube"));
    let mut viewer = Viewer3D::new(scene, Vec::new(), None);
    let (rgba, stats) = rasterize_rgba(&mut viewer, 96, 96, None).expect("cube raster");
    assert!(stats.covered_pixels > 0);
    let mut shades = std::collections::HashSet::new();
    for pixel in rgba.as_chunks::<4>().0 {
        if pixel[3] != 0 {
            shades.insert((pixel[0], pixel[1], pixel[2]));
        }
    }
    assert!(
        shades.len() > 3,
        "a lit cube must show face-to-face shading"
    );
}

fn base_mesh_pos_only(
    name: &str,
    positions: &[[f32; 3]],
    face_indices: &[(u32, [u32; 3])],
) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&(face_indices.len() as u32).to_le_bytes());
    data.extend_from_slice(&(positions.len() as u32).to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes()); // normals
    data.extend_from_slice(&0u32.to_le_bytes()); // diffuse
    data.extend_from_slice(&0u32.to_le_bytes()); // specular
    data.extend_from_slice(&0u32.to_le_bytes()); // texcoords
    for p in positions {
        for v in p {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (shading, p) in face_indices {
        data.extend_from_slice(&shading.to_le_bytes());
        for c in p.iter() {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    block(BASE, data)
}

#[test]
fn u3d_base_mesh_adjacency_charges_budget_and_honors_cancel() {
    // T04-001: degenerate base-mesh faces all referencing position 0 used to
    // trigger an O(F^2) Vec::contains scan in rebuild_adjacency with zero
    // Budget ticks and no cancellation polling.
    const NAME: &str = "DegenerateAdj";
    const FACES: u32 = 2_000;
    let decl = mesh_decl(
        NAME,
        true,
        FACES,
        2,
        0,
        0,
        0,
        0,
        &[shading_desc(0, &[])],
        1,
        2,
    );
    let mesh_chain = chain(NAME, 1, &[decl]);
    let model_chain = chain(
        "DegenerateAdjNode",
        0,
        &[model_node("DegenerateAdjNode", "", identity(), NAME, 3)],
    );
    let face_indices: Vec<(u32, [u32; 3])> = (0..FACES).map(|_| (0, [0, 0, 0])).collect();
    let base = base_mesh_pos_only(NAME, &[[0.0, 0.0, 0.0]], &face_indices);
    // A progressive block with a mismatched start resolution immediately errors
    // with Invalid right after decode_base returns — before build_geometry runs.
    let mut bad_prog = Vec::new();
    bad_prog.extend_from_slice(&str_bytes(NAME));
    bad_prog.extend_from_slice(&0u32.to_le_bytes()); // chain index
    bad_prog.extend_from_slice(&999u32.to_le_bytes()); // wrong start resolution
    bad_prog.extend_from_slice(&1000u32.to_le_bytes());
    let file = u3d(
        0x0C,
        1.0,
        &[mesh_chain, model_chain, base, block(PROGRESSIVE, bad_prog)],
    );

    // 1. Op budget: decode_base face loop uses ~2,000 ops; rebuild_adjacency
    // must charge ~2,000 more ops and hit max_ops = 3_000 BEFORE reaching the
    // invalid progressive block.
    let tight = Limits {
        max_ops: 3_000,
        ..Limits::TEST
    };
    let err = decode_u3d(&file, &tight, None)
        .expect_err("rebuild_adjacency must enforce op budget before returning");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "op budget"),
        "expected op budget error inside rebuild_adjacency, got {err:?}"
    );

    // 2. Cancellation: cancel flips true on the 3rd poll (after 2 * 1024 = 2048
    // ops, i.e., after decode_base's face loop finishes). rebuild_adjacency
    // must poll cancel and return Cancelled before reaching the progressive block.
    let polls = std::sync::atomic::AtomicUsize::new(0);
    let cancel = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2;
    let err = decode_u3d(&file, &Limits::TEST, Some(&cancel))
        .expect_err("rebuild_adjacency must poll cancellation");
    assert!(
        matches!(&err, reader_3d::Error::Cancelled),
        "expected Cancelled inside rebuild_adjacency, got {err:?}"
    );
}

#[test]
fn u3d_progressive_staymove_charges_budget_and_honors_cancel() {
    // T04-002: a base mesh where all F faces share split position 0 and each
    // carries two distinct other positions used to drive quadratic uncharged,
    // uncancellable Vec::contains scans inside decode_progressive's stay/move
    // loop.
    const NAME: &str = "StayMoveBomb";
    const FACES: u32 = 1_500;
    const POSITIONS: u32 = FACES * 2 + 1;
    let decl = mesh_decl(
        NAME,
        true,
        FACES + 4,
        POSITIONS + 1,
        0,
        0,
        0,
        0,
        &[shading_desc(0, &[])],
        POSITIONS,
        POSITIONS + 1,
    );
    let mesh_chain = chain(NAME, 1, &[decl]);
    let model_chain = chain(
        "StayMoveBombNode",
        0,
        &[model_node("StayMoveBombNode", "", identity(), NAME, 3)],
    );
    let positions: Vec<[f32; 3]> = (0..POSITIONS).map(|i| [i as f32, 0.0, 0.0]).collect();
    let face_indices: Vec<(u32, [u32; 3])> =
        (0..FACES).map(|i| (0, [0, 2 * i + 1, 2 * i + 2])).collect();
    let base = base_mesh_pos_only(NAME, &positions, &face_indices);

    // One progressive update splitting position 0, with stay/move decisions for
    // all F incident faces and then truncated before the new position so any
    // uncharged pass falls through to Invalid instead of Limit/Cancelled.
    let mut prog = Vec::new();
    prog.extend_from_slice(&str_bytes(NAME));
    prog.extend_from_slice(&0u32.to_le_bytes()); // chain index
    prog.extend_from_slice(&POSITIONS.to_le_bytes()); // start
    prog.extend_from_slice(&(POSITIONS + 1).to_le_bytes()); // end
    prog.extend_from_slice(&0u32.to_le_bytes()); // split = 0
    prog.extend_from_slice(&0u16.to_le_bytes()); // nd
    prog.extend_from_slice(&0u16.to_le_bytes()); // ns
    prog.extend_from_slice(&0u16.to_le_bytes()); // nt
    prog.extend_from_slice(&0u32.to_le_bytes()); // new_face_count
    for i in 0..FACES {
        prog.push((i & 1) as u8); // alternating stay/move decisions
    }
    // New position (dx=1, dy=0, dz=0) so this progressive update completes if
    // uncharged, followed by a second progressive block with a wrong start
    // resolution that errors with Invalid before build_geometry ever runs.
    prog.push(0); // signs
    prog.extend_from_slice(&1u32.to_le_bytes()); // dx
    prog.extend_from_slice(&0u32.to_le_bytes()); // dy
    prog.extend_from_slice(&0u32.to_le_bytes()); // dz
    let mut bad_prog2 = Vec::new();
    bad_prog2.extend_from_slice(&str_bytes(NAME));
    bad_prog2.extend_from_slice(&0u32.to_le_bytes()); // chain index
    bad_prog2.extend_from_slice(&999u32.to_le_bytes()); // wrong start
    bad_prog2.extend_from_slice(&1000u32.to_le_bytes());
    let file = u3d(
        0x0C,
        1.0,
        &[
            mesh_chain,
            model_chain,
            base,
            block(PROGRESSIVE, prog),
            block(PROGRESSIVE, bad_prog2),
        ],
    );

    // decode_base (~1,500) + rebuild_adjacency (~1,500) = ~3,015 ops.
    // The stay/move loop over 1,500 old faces must charge >= 1,500 more ops
    // and trip max_ops = 3_800 before hitting the truncated tail.
    let tight = Limits {
        max_ops: 3_800,
        ..Limits::TEST
    };
    let err = decode_u3d(&file, &tight, None).expect_err("stay/move loop must charge Budget ops");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "op budget"),
        "expected op budget inside progressive stay/move, got {err:?}"
    );

    // Cancellation: trigger cancel after 4 polls (4096 ops — after decode_base
    // and rebuild_adjacency have finished, during stay/move).
    let polls = std::sync::atomic::AtomicUsize::new(0);
    let cancel = || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 4;
    let err = decode_u3d(&file, &Limits::TEST, Some(&cancel))
        .expect_err("stay/move loop must poll cancellation");
    assert!(
        matches!(&err, reader_3d::Error::Cancelled),
        "expected Cancelled inside progressive stay/move, got {err:?}"
    );
}

#[test]
fn u3d_shading_grouping_charges_budget_for_mesh_and_lines() {
    // T04-003: U3D scene assembly grouped faces/lines/points by linear Vec::find
    // over up to max_materials shadings with no Budget tick or cancel poll.
    const SHADINGS: u32 = 400;
    const FACES: u32 = 1_500;
    let shadings: Vec<Vec<u8>> = (0..SHADINGS).map(|_| shading_desc(0, &[])).collect();
    let decl = mesh_decl("GroupMesh", true, FACES, 3, 0, 0, 0, 0, &shadings, 3, 3);
    let mesh_chain = chain("GroupMesh", 1, &[decl]);
    let model_chain = chain(
        "GroupMeshNode",
        0,
        &[model_node("GroupMeshNode", "", identity(), "GroupMesh", 3)],
    );
    let face_indices: Vec<(u32, [u32; 3])> =
        (0..FACES).map(|i| (i % SHADINGS, [0, 1, 2])).collect();
    let base = base_mesh_pos_only(
        "GroupMesh",
        &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        &face_indices,
    );
    let mesh_file = u3d(0x0C, 1.0, &[mesh_chain, model_chain, base]);

    // read_shadings (400) + decode_base (1500) + rebuild_adjacency (1500) +
    // assembly (1500) = ~4915 ops without grouping ticks; with grouping ticks
    // (+1500) total is ~6415 ops. A 5_500 op cap proves grouping itself charges.
    let tight_mesh = Limits {
        max_ops: 5_500,
        ..Limits::TEST
    };
    let err = decode_u3d(&mesh_file, &tight_mesh, None)
        .expect_err("mesh shading grouping must charge Budget ops");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "op budget"),
        "expected op budget in mesh grouping, got {err:?}"
    );

    // Line-set arm: 1 update declaring 1,500 lines; decode_lines ticks per
    // position update (~3 ops), so grouping + assembly must trip max_ops = 1_000.
    const LINES: u32 = 1_500;
    let line_decl = primitive_decl(LINE_SET, "GroupLines", LINES, 2, 0, 2);
    let line_chain = chain("GroupLines", 1, &[line_decl]);
    let line_model = chain(
        "GroupLinesNode",
        0,
        &[model_node(
            "GroupLinesNode",
            "",
            identity(),
            "GroupLines",
            3,
        )],
    );
    let mut line_data = Vec::new();
    line_data.extend_from_slice(&str_bytes("GroupLines"));
    line_data.extend_from_slice(&0u32.to_le_bytes()); // chain index
    line_data.extend_from_slice(&0u32.to_le_bytes()); // start
    line_data.extend_from_slice(&2u32.to_le_bytes()); // end
    for curr in 0..2u32 {
        line_data.extend_from_slice(&0u32.to_le_bytes()); // split
        line_data.push(0); // pos signs
        line_data.extend_from_slice(&(curr + 1).to_le_bytes()); // dx
        line_data.extend_from_slice(&0u32.to_le_bytes());
        line_data.extend_from_slice(&0u32.to_le_bytes());
        line_data.extend_from_slice(&1u32.to_le_bytes()); // 1 normal
        line_data.push(0); // norm signs
        line_data.extend_from_slice(&0u32.to_le_bytes());
        line_data.extend_from_slice(&1u32.to_le_bytes());
        line_data.extend_from_slice(&0u32.to_le_bytes());
        let n_lines = if curr == 0 { 0 } else { LINES };
        line_data.extend_from_slice(&n_lines.to_le_bytes());
        for _ in 0..n_lines {
            line_data.extend_from_slice(&0u32.to_le_bytes()); // shading
            line_data.extend_from_slice(&0u32.to_le_bytes()); // first pos
            line_data.extend_from_slice(&0u32.to_le_bytes()); // n0
            line_data.extend_from_slice(&0u32.to_le_bytes()); // n1
        }
    }
    let line_file = u3d(
        0x0C,
        1.0,
        &[line_chain, line_model, block(LINE_CONT, line_data)],
    );
    let tight_lines = Limits {
        max_ops: 1_000,
        ..Limits::TEST
    };
    let err = decode_u3d(&line_file, &tight_lines, None)
        .expect_err("line shading grouping must charge Budget ops");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "op budget"),
        "expected op budget in line grouping, got {err:?}"
    );
}

fn prc_tess_face_color_bomb(used: u32, face_data: &[u32]) -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    b.u32(9); // 3 positions
    for (x, y, z) in [(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0)] {
        b.double(x);
        b.double(y);
        b.double(z);
    }
    b.put(true); // has_faces
    b.put(false); // has_loops
    b.put(true); // must_recalculate
    b.bits(0, 8);
    b.double(1.0);
    b.u32(0); // normals
    b.u32(0); // wires
    b.u32(0); // tri indices
    b.u32(1); // 1 face
    b.u32(174); // TESS_Face
    b.u32(0); // attr_count
    b.u32(0); // start_wire
    b.u32(0); // wire_sizes
    b.u32(used);
    b.u32(0); // start_tri
    b.u32(face_data.len() as u32);
    for &word in face_data {
        b.u32(word);
    }
    b.u32(0); // tex_k
    b.put(true); // has_colors
    b.put(false); // rgba = false
    b.put(false); // optimized = false
    // Intentionally truncated: without budget/corner caps read_colors allocates
    // the full declared Vec<[u8; 4]> before failing with Invalid on EOF.
    b.finish()
}

#[test]
fn prc_face_colors_respect_corner_and_scene_byte_budgets() {
    // T04-004: (a) four TRI-family groups each under max_indices summed to
    // 4 * count * 3 corners and allocated outside Budget::max_scene_bytes.
    let four_tris = prc_file(
        &prc_globals_fixture(),
        &prc_tree_fixture(1),
        &prc_tess_face_color_bomb(
            0x0002 | 0x0020 | 0x0200 | 0x2000,
            &[400_000, 400_000, 400_000, 400_000],
        ),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let err = decode_prc(&four_tris, &Limits::TEST, None)
        .expect_err("summed TRI-family corners over max_indices must fail with Limit");
    assert!(
        matches!(&err, reader_3d::Error::Limit(_)),
        "expected Limit for summed TRI corners, got {err:?}"
    );

    // (b) A single TRI group whose corner count fits max_indices must still be
    // charged to Budget::max_scene_bytes before read_colors reserves memory.
    let over_scene_bytes = prc_file(
        &prc_globals_fixture(),
        &prc_tree_fixture(1),
        &prc_tess_face_color_bomb(0x0002, &[2_000]),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let tight_bytes = Limits {
        max_scene_bytes: 8_192,
        ..Limits::TEST
    };
    let err = decode_prc(&over_scene_bytes, &tight_bytes, None)
        .expect_err("PRC face colours must be charged to max_scene_bytes");
    assert!(
        matches!(&err, reader_3d::Error::Limit(_)),
        "expected Limit for PRC colour scene byte budget, got {err:?}"
    );

    // (c) A FAN group with a huge raw n word must be rejected in face_corners
    // before read_colors tries to reserve it.
    let huge_fan = prc_file(
        &prc_globals_fixture(),
        &prc_tree_fixture(1),
        &prc_tess_face_color_bomb(0x0004, &[1, 10_000_000]),
        &prc_model_fixture([1, 2, 3, 4]),
    );
    let err = decode_prc(&huge_fan, &Limits::TEST, None)
        .expect_err("huge FAN n must fail with Limit before allocation");
    assert!(
        matches!(&err, reader_3d::Error::Limit(_)),
        "expected Limit for huge FAN n, got {err:?}"
    );
}

fn solid_rgba_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let row: Vec<u8> = rgba
            .iter()
            .copied()
            .cycle()
            .take((width as usize) * 4)
            .collect();
        let mut buf = Vec::with_capacity(row.len() * height as usize);
        for _ in 0..height {
            buf.extend_from_slice(&row);
        }
        writer.write_image_data(&buf).expect("png data");
    }
    out
}

#[test]
fn u3d_texture_count_and_aggregate_decoded_budget_are_enforced() {
    // T04-005 (a): U3D must enforce limits.max_textures, matching PRC.
    let mut many_tex_blocks = Vec::new();
    for i in 0..5u32 {
        many_tex_blocks.push(texture_decl(&format!("T{i}"), 2, 2, 0x0F, PNG.len()));
    }
    let many_tex_file = u3d(0x0C, 1.0, &many_tex_blocks);
    let tight_count = Limits {
        max_textures: 3,
        ..Limits::TEST
    };
    let err = decode_u3d(&many_tex_file, &tight_count, None)
        .expect_err("U3D must enforce limits.max_textures");
    assert!(
        matches!(&err, reader_3d::Error::Limit(m) if m == "texture count"),
        "expected texture count limit, got {err:?}"
    );

    // T04-005 (b): Viewer3D must enforce limits.max_texture_bytes across the
    // whole scene (not per texture, and not hardcoded to Limits::DESKTOP),
    // stopping after the aggregate cap and rendering the rest with diffuse.
    let png_256 = solid_rgba_png(256, 256, [40, 180, 90, 255]); // 256 KiB RGBA each
    const K: u32 = 4; // 1 MiB total decoded, over a 512 KiB aggregate cap
    let shadings: Vec<Vec<u8>> = (0..K).map(|_| shading_desc(0, &[2])).collect();
    let decl = mesh_decl("TexQuad", true, K, 4, 0, 0, 0, 4, &shadings, 4, 4);
    let mut mod_data = Vec::new();
    mod_data.extend_from_slice(&str_bytes("TexQuad"));
    mod_data.extend_from_slice(&0u32.to_le_bytes()); // chain index
    mod_data.extend_from_slice(&1u32.to_le_bytes()); // attrs: mesh
    mod_data.extend_from_slice(&K.to_le_bytes()); // shading list count
    for i in 0..K {
        mod_data.extend_from_slice(&1u32.to_le_bytes());
        mod_data.extend_from_slice(&str_bytes(&format!("Sh{i}")));
    }
    let mesh_chain = chain("TexQuad", 1, &[decl, block(SHADING, mod_data)]);
    let model_chain = chain(
        "TexQuadNode",
        0,
        &[model_node("TexQuadNode", "", identity(), "TexQuad", 3)],
    );
    let mut blocks = vec![mesh_chain, model_chain];
    for i in 0..K {
        let tex_name = format!("BigTex{i}");
        let mat_name = format!("Mat{i}");
        let sh_name = format!("Sh{i}");
        blocks.push(texture_decl(&tex_name, 256, 256, 0x0F, png_256.len()));
        blocks.push(material(&mat_name));
        blocks.push(shader(&sh_name, &mat_name, Some(&tex_name)));
        blocks.push(texture_cont(&tex_name, 0, &png_256));
    }
    let positions = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    let texcoords = [
        [0.0, 0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0, 0.0],
        [1.0, 1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
    ];
    let face_indices: Vec<(u32, [u32; 3], [u32; 3])> =
        (0..K).map(|i| (i, [0, 1, 2], [0, 1, 2])).collect();
    blocks.push(base_mesh(
        "TexQuad",
        K,
        4,
        4,
        &positions,
        &texcoords,
        &face_indices,
    ));
    let tex_scene_file = u3d(0x0C, 1.0, &blocks);

    let cap_limits = Limits {
        max_texture_bytes: 512 * 1024, // fits 2 × 256 KiB, rejects 3rd and 4th
        ..Limits::TEST
    };
    let scene = Arc::new(decode_u3d(&tex_scene_file, &cap_limits, None).expect("textured scene"));
    assert_eq!(scene.textures.len(), K as usize);
    let mut viewer = Viewer3D::new(scene, Vec::new(), None);
    let (_rgba, stats) = rasterize_rgba(&mut viewer, 32, 32, None).expect("rasterize");
    assert!(stats.covered_pixels > 0);
    let decoded_count = (0..K)
        .filter(|&i| viewer.texture_image(i).is_some())
        .count();
    let decoded_bytes: usize = (0..K)
        .filter_map(|i| viewer.texture_image(i).map(|img| img.rgba.len()))
        .sum();
    assert_eq!(
        decoded_count, 2,
        "only 2 × 256 KiB textures fit in the 512 KiB aggregate budget, got {decoded_count}"
    );
    assert!(
        decoded_bytes as u64 <= cap_limits.max_texture_bytes,
        "aggregate decoded bytes {decoded_bytes} exceeded cap {}",
        cap_limits.max_texture_bytes
    );
}
