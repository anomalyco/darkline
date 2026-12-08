//! 3D PDFs: synthetic U3D/PRC payloads and adversarial mutations, the viewer's camera and
//! `GoTo3DView` state machine, the posterless page fallback, save/reassembly preservation and
//! scene lifetime.
//!
//! The synthetic encoders live here, never in a production crate; the decoder, viewer and
//! rasteriser under test are the real ones in `reader-3d`, and the PDFs are read and written
//! through `reader-core` and `reader-ops`.

use reader_core::outline::LinkTarget;
use reader_core::reader_3d::{
    self, CrossSection, GoTo3DViewTarget, LightingScheme, Limits, Projection, RenderMode,
    Scene, Vec3, ViewSpec, Viewer3D,
};
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, AssembleOptions, Op, Pick, SaveMode, SaveOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use tear_host::{expect_eq, g, Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use crate::common;

/// Planted in this host, not in the core: a previous view stops at the first instead of
/// wrapping around, so a `GoTo3DView /P` at the first view does nothing.
const BUG: &str = "pdf3d-goto-prev-no-wrap";
const HOST: &str = "models";

// ---- A two-page PDF with one cube model and GoTo3DView links ----------------------------

fn obj(body: impl Into<Vec<u8>>) -> Vec<u8> {
    body.into()
}

fn stream(data: &[u8], dict: &str) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

fn pdf_fixture() -> Vec<u8> {
    let cube = u3d_cube();
    let c2w0 = "[1 0 0 0 1 0 0 0 1 0 0 -5]";
    let c2w1 = "[1 0 0 0 0 1 0 -1 0 0 5 0]";
    let c2w2 = "[0 0 1 0 1 0 -1 0 0 5 0 0]";
    let view0 = obj(format!(
        "<</Type/3DView/XN(Iso)/IN(iso)/MS/M/C2W {c2w0}/CO 5/P<</Subtype/P/FOV 45/PS/W/CS/ANF>>/BG<</Subtype/SC/CS/DeviceRGB/C[1 1 1]/EA false>>/RM<</Subtype/Solid>>/LS<</Subtype/CAD>>/SA[<</Type/3DCrossSection/C[0 0 0]/O[null 0 0]/IV true/IC[/DeviceRGB 0 1 0]>>]/NA[<</Type/3DNode/N(CubeNode)/V true/O 1>>]/NR true>>"
    ));
    let view1 = obj(format!(
        "<</Type/3DView/XN(Top)/IN(top)/MS/M/C2W {c2w1}/CO 5/P<</Subtype/P/FOV 60/CS/XNF/N 0.1/F 100>>/RM<</Subtype/Wireframe>>/LS<</Subtype/Day>>>>"
    ));
    let view2 = obj(format!(
        "<</Type/3DView/XN(Side)/IN(side)/MS/M/C2W {c2w2}/CO 5/P<</Subtype/O/OS 1/CS/XNF/N 0/F 100>>/RM<</Subtype/Solid>>/LS<</Subtype/Headlamp>>>>"
    ));
    let three_d = obj(
        "<</Type/Annot/Subtype/3D/Rect[50 50 250 250]/3DD 8 0 R/3DV 0/3DB[-90 -90 90 90]/3DI false/3DU<</TU(mm)/TSm 0.001/TSn 1/DU(mm)/DSm 1/DSn 1>>/3DA<</A/XA/D/PI/AIS/L/DIS/U/TB false/NP true/Transparent false>>/P 4 0 R>>",
    );
    let link0 = obj("<</Type/Annot/Subtype/Link/Rect[10 10 100 30]/A<</S/GoTo3DView/TA 7 0 R/V 0>>>>");
    let link1 = obj("<</Type/Annot/Subtype/Link/Rect[20 20 110 40]/A<</S/GoTo3DView/TA 7 0 R/V 1>>>>");
    pdf(&[
        obj("<</Type/Catalog/Pages 2 0 R>>"),
        obj("<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>"),
        obj("<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 300]/Annots[5 0 R]/Contents 6 0 R>>"),
        obj("<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 300]/Annots[7 0 R 13 0 R]/Contents 12 0 R>>"),
        link0,
        stream(b"", ""),
        three_d,
        stream(&cube, "/Type/3D/Subtype/U3D/VA[9 0 R 10 0 R 11 0 R]/DV 0"),
        view0,
        view1,
        view2,
        stream(b"", ""),
        link1,
    ])
}

// ---- U3D: a no-compression cube (the format's simplest valid scene) ---------------------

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
fn mesh_decl(name: &str, exclude_normals: bool, faces: u32, positions: u32, normals: u32, diffuse: u32, specular: u32, texcoords: u32, shadings: &[Vec<u8>], min_res: u32, max_res: u32) -> Vec<u8> {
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

fn base_mesh_data(name: &str, faces: u32, pos: u32, positions: &[[f32; 3]], face_indices: &[(u32, [u32; 3])]) -> Vec<u8> {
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

struct Fields {
    positions_at: Option<usize>,
    faces_at: Option<usize>,
}

fn u3d_cube_with(parent: &str) -> (Vec<u8>, Fields) {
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
    let faces = [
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
    let decl = mesh_decl("CubeMesh", true, 12, 8, 0, 0, 0, 0, &[shading_desc(0, &[])], 8, 8);
    let mesh_chain = chain("CubeMesh", 1, &[decl, shader("CubeShader", "CubeMat"), material("CubeMat")]);
    let root_chain = chain("CubeRoot", 0, &[group_node("CubeRoot", "")]);
    let model_chain = chain("CubeNode", 0, &[model_node("CubeNode", parent, "CubeMesh")]);
    let base = block(BASE, base_mesh_data("CubeMesh", 12, 8, &positions, &faces));
    let bytes = u3d(&[root_chain, model_chain, mesh_chain, base]);
    let positions_at = bytes.windows(12).position(|w| w == [0x00, 0x00, 0x80, 0xbf, 0x00, 0x00, 0x80, 0xbf, 0x00, 0x00, 0x80, 0xbf]);
    let faces_at = bytes.windows(10).position(|w| w == b"\x08\x00CubeMesh").map(|i| i + 18);
    (bytes, Fields { positions_at, faces_at })
}

fn u3d_cube() -> Vec<u8> {
    u3d_cube_with("CubeRoot").0
}

// ---- PRC: one triangle (ISO 14739-1 container with five zlib sections) --------------------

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
    fn double(&mut self, value: f64) {
        if value == 0.0 {
            self.bits(0b01, 2);
        } else if value == 1.0 {
            self.bits(0b0000, 4);
            self.put(false);
        } else if value == 0.5 {
            self.bits(0b1000, 4);
            self.put(false);
        } else {
            // The fixtures use only 0, 0.5, 1 and -1 (and positions are f32).
            self.bits(0b10011, 5);
            self.put(true);
            self.put(false);
        }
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

fn prc_tess_fixture() -> Vec<u8> {
    let mut b = PrcBits::new();
    b.u32(305);
    prc_same_base(&mut b);
    b.u32(1);
    b.u32(172);
    b.put(false);
    b.u32(9);
    for (x, y, z) in [(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0)] {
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
    prc_file_encoded(&prc_zlib_stored(globals), &prc_zlib_stored(tree), &prc_zlib_stored(tess), &prc_zlib_stored(model))
}

fn prc_triangle() -> Vec<u8> {
    prc_file(&prc_globals_fixture(), &prc_tree_fixture(), &prc_tess_fixture(), &prc_model_fixture(1))
}

// ---- Mutation and decode checks ---------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    Ok,
    Err,
    Either,
}

fn mutation(kind: u8, param: u32) -> (Vec<u8>, Expect) {
    match kind {
        0 => (u3d_cube(), Expect::Ok),
        1 => (prc_triangle(), Expect::Ok),
        2 => {
            let mut b = u3d_cube();
            b.truncate(b.len() / 2);
            (b, Expect::Err)
        }
        3 => {
            let mut b = prc_triangle();
            b.truncate(80);
            (b, Expect::Err)
        }
        4 => {
            let (mut b, fields) = u3d_cube_with("CubeRoot");
            let at = fields.faces_at.unwrap_or(4);
            let at = at.min(b.len().saturating_sub(4));
            put_u32(&mut b, at, 0xFFFF_FFFF);
            (b, Expect::Err)
        }
        5 => {
            // A 16 MiB zlib bomb in the tessellation section, past Limits::TEST's 8 MiB cap.
            use std::io::Write;
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            let zeros = vec![0u8; 16 << 20];
            let _ = enc.write_all(&zeros);
            let bomb = enc.finish().unwrap_or_default();
            let b = prc_file_encoded(
                &prc_zlib_stored(&prc_globals_fixture()),
                &prc_zlib_stored(&prc_tree_fixture()),
                &bomb,
                &prc_zlib_stored(&prc_model_fixture(1)),
            );
            (b, Expect::Err)
        }
        6 => (u3d_cube_with("CubeNode").0, Expect::Err),
        7 => {
            let (mut b, fields) = u3d_cube_with("CubeRoot");
            if let Some(at) = fields.positions_at
                && at + 4 <= b.len()
            {
                b[at..at + 4].copy_from_slice(&0x7FC0_0000u32.to_le_bytes());
            }
            (b, Expect::Either)
        }
        8 => {
            let mut b = if param.is_multiple_of(2) { u3d_cube() } else { prc_triangle() };
            if !b.is_empty() {
                let at = (param as usize) % b.len();
                b[at] ^= 1 << (param % 8);
            }
            (b, Expect::Either)
        }
        9 => (prc_file(&prc_globals_fixture(), &prc_tree_fixture(), &prc_tess_fixture(), &prc_model_fixture(99)), Expect::Either),
        _ => (u3d_cube_with("CubeRoot").0, Expect::Ok),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DecodeReply {
    kind: u8,
    ok: bool,
    code: String,
    vertices: u64,
    triangles: u64,
    nodes: u64,
    meshes: u64,
    materials: u64,
    hash: u64,
    deterministic: bool,
    finite: bool,
    panic: bool,
}

fn hash_scene(scene: &Scene) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x100_0000_01b3);
    };
    for v in &scene.vertices {
        for x in v.pos {
            mix(u64::from(x.to_bits()));
        }
        for x in v.normal {
            mix(u64::from(x.to_bits()));
        }
        for x in v.uv {
            mix(u64::from(x.to_bits()));
        }
        mix(u64::from(u32::from_le_bytes(v.color)));
    }
    for &i in &scene.triangle_indices {
        mix(u64::from(i));
    }
    for &i in &scene.line_indices {
        mix(u64::from(i));
    }
    for &i in &scene.point_indices {
        mix(u64::from(i));
    }
    mix(scene.vertices.len() as u64);
    mix(scene.triangle_indices.len() as u64);
    mix(scene.nodes.len() as u64);
    h
}

fn finite_scene(scene: &Scene) -> bool {
    let v = scene.vertices.iter().all(|v| v.pos.iter().all(|x| x.is_finite()) && v.normal.iter().all(|x| x.is_finite()) && v.uv.iter().all(|x| x.is_finite()));
    let b = scene.bounds.min.is_finite() && scene.bounds.max.is_finite() && scene.bounds.radius.is_finite();
    let n = scene.nodes.iter().all(|n| n.local.is_finite() && n.world.is_finite());
    v && b && n
}

fn decode_once(bytes: &[u8]) -> Result<Scene, String> {
    catch_unwind(AssertUnwindSafe(|| reader_3d::decode(bytes, &Limits::TEST, None)))
        .map_err(|_| "panic".to_string())?
        .map_err(|e| e.to_string())
}

fn decode_report(kind: u8, param: u32) -> DecodeReply {
    let (bytes, _expect) = mutation(kind, param);
    let first = decode_once(&bytes);
    let second = decode_once(&bytes);
    match first {
        Err(code) => {
            let deterministic = matches!(&second, Err(e) if *e == code);
            let panic = code == "panic";
            DecodeReply { kind, ok: false, code, vertices: 0, triangles: 0, nodes: 0, meshes: 0, materials: 0, hash: 0, deterministic, finite: true, panic }
        }
        Ok(scene) => {
            let hash = hash_scene(&scene);
            let deterministic = matches!(&second, Ok(s) if hash_scene(s) == hash && s.vertices.len() == scene.vertices.len() && s.triangle_indices.len() == scene.triangle_indices.len());
            DecodeReply {
                kind,
                ok: true,
                code: String::new(),
                vertices: scene.vertices.len() as u64,
                triangles: scene.triangle_indices.len() as u64 / 3,
                nodes: scene.nodes.len() as u64,
                meshes: scene.parts.len() as u64,
                materials: scene.materials.len() as u64,
                hash,
                deterministic,
                finite: finite_scene(&scene),
                panic: false,
            }
        }
    }
}

// ---- The viewer's state machine ---------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Action {
    kind: u8,
    a: i32,
    b: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Snap {
    view: Option<usize>,
    c2w: [f64; 12],
    eye: [f64; 3],
    target: [f64; 3],
    forward: [f64; 3],
    distance: f64,
    near: f64,
    far: f64,
    projection: String,
    fov: Option<f64>,
    width: f64,
    height: f64,
    render_mode: String,
    lighting: String,
    visible: BTreeMap<String, bool>,
    sections: usize,
    live: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RenderSnap {
    hash: u64,
    hash2: u64,
    covered: u32,
    non_finite: u32,
    dropped: u32,
    batches: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LinkSnap {
    page: usize,
    annot: Option<u32>,
    target_page: Option<usize>,
    target_annot: Option<u32>,
    view: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SaveReply {
    ok: bool,
    error: String,
    pages: usize,
    stream_bytes: Vec<usize>,
    hashes: Vec<u64>,
    links: Vec<LinkSnap>,
    original_hash: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Reply {
    View { snap: Box<Snap>, render: Option<RenderSnap>, view: Option<usize>, error: String },
    Decode(DecodeReply),
    Save(SaveReply),
    Poster { non_white: u64, error: String },
    Ack { live: usize },
}

fn snap(viewer: &Viewer3D, live: usize) -> Snap {
    let camera = viewer.camera();
    let scene = viewer.scene();
    let (w, h) = viewer.viewport();
    let aspect = w / h.max(1e-6);
    let (near, far) = camera.near_far(aspect, &scene.bounds, camera.clipping);
    let projection = match camera.projection {
        Projection::Perspective { fov_deg, .. } => ("perspective".to_string(), Some(fov_deg)),
        Projection::Orthographic { .. } => ("orthographic".to_string(), None),
    };
    let mut visible = BTreeMap::new();
    for node in &scene.nodes {
        if let Some(v) = viewer.node_visible(scene.nodes.iter().position(|n| n.name == node.name).unwrap_or(0) as u32) {
            visible.insert(node.name.clone(), v);
        }
    }
    Snap {
        view: viewer.current_view(),
        c2w: viewer.c2w(),
        eye: camera.eye().to_array(),
        target: camera.target.to_array(),
        forward: camera.forward().to_array(),
        distance: camera.distance,
        near,
        far,
        projection: projection.0,
        fov: projection.1,
        width: w,
        height: h,
        render_mode: format!("{:?}", viewer.render_mode()),
        lighting: format!("{:?}", viewer.lighting()),
        visible,
        sections: viewer.cross_sections().len(),
        live,
    }
}

fn render_snap(viewer: &mut Viewer3D, size: u32) -> Result<RenderSnap, String> {
    let batches = viewer.draw_batches().len();
    let (_, first) = reader_3d::rasterize_rgba(viewer, size.max(16), size.max(16), None).map_err(|e| e.to_string())?;
    let (_, second) = reader_3d::rasterize_rgba(viewer, size.max(16), size.max(16), None).map_err(|e| e.to_string())?;
    Ok(RenderSnap { hash: first.hash, hash2: second.hash, covered: first.covered_pixels, non_finite: first.non_finite_depth, dropped: first.dropped_triangles, batches })
}

fn link_snaps(doc: &Document, page: usize) -> Vec<LinkSnap> {
    doc.links(page)
        .into_iter()
        .filter_map(|l| match l.target {
            LinkTarget::View3D { page: target_page, annot, view } => Some(LinkSnap {
                page,
                annot: None,
                target_page,
                target_annot: annot,
                view: match view {
                    GoTo3DViewTarget::Index(i) => format!("index {i}"),
                    GoTo3DViewTarget::Name(n) => format!("name {n}"),
                    GoTo3DViewTarget::First => "first".into(),
                    GoTo3DViewTarget::Last => "last".into(),
                    GoTo3DViewTarget::Next => "next".into(),
                    GoTo3DViewTarget::Prev => "previous".into(),
                    GoTo3DViewTarget::Default => "default".into(),
                    GoTo3DViewTarget::Direct(_) => "inline".into(),
                },
            }),
            _ => None,
        })
        .collect()
}

fn save_doc(bytes: &[u8], picks_kind: u8, original_hash: u64) -> SaveReply {
    let picks = match picks_kind {
        0 => vec![Pick { source: 0, page: 0, rotate: 0 }, Pick { source: 0, page: 1, rotate: 0 }],
        1 => vec![
            Pick { source: 0, page: 0, rotate: 0 },
            Pick { source: 0, page: 1, rotate: 0 },
            Pick { source: 0, page: 1, rotate: 0 },
        ],
        _ => vec![Pick { source: 0, page: 0, rotate: 0 }],
    };
    let run = || -> reader_core::Result<SaveReply> {
        let source = Arc::new(reader_ops::Bytes::Owned(bytes.to_vec()));
        let mut doc = edit::open(source, None, None)?;
        doc.apply(Op::SetPages { picks, options: AssembleOptions::default() })?;
        let opts = SaveOptions { mode: SaveMode::Rewrite, object_streams: Some(false), ..Default::default() };
        let mut saved = Vec::new();
        doc.save_to(&mut saved, &opts)?;
        let reopened = Document::from_bytes(saved, None)?;
        let pages = reopened.page_count();
        let mut stream_bytes = Vec::new();
        let mut hashes = Vec::new();
        for page in 0..pages {
            let models = reopened.models_3d(page);
            for info in &models {
                stream_bytes.push(info.stream_bytes);
                let (scene, _) = reopened.decode_model_3d(page, info.annot_index, &Limits::TEST, &CancelToken::new())?;
                hashes.push(hash_scene(&scene));
            }
        }
        let links = (0..pages).flat_map(|p| link_snaps(&reopened, p)).collect();
        Ok(SaveReply { ok: true, error: String::new(), pages, stream_bytes, hashes, links, original_hash })
    };
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => SaveReply { ok: false, error: e.to_string(), pages: 0, stream_bytes: Vec::new(), hashes: Vec::new(), links: Vec::new(), original_hash },
        Err(_) => SaveReply { ok: false, error: "panic".into(), pages: 0, stream_bytes: Vec::new(), hashes: Vec::new(), links: Vec::new(), original_hash },
    }
}

pub struct App {
    bytes: Vec<u8>,
    doc: Document,
    viewer: Option<Viewer3D>,
    original_hash: u64,
    bug: bool,
    dir: std::path::PathBuf,
    /// The process's live scenes when this trial opened: what earlier trials left is not ours.
    live_baseline: usize,
}

fn with_bug(bug: bool, target: &GoTo3DViewTarget) -> GoTo3DViewTarget {
    if bug && matches!(target, GoTo3DViewTarget::Prev) {
        GoTo3DViewTarget::First
    } else {
        target.clone()
    }
}

impl App {
    fn viewer(&mut self) -> Result<&mut Viewer3D, Failure> {
        if self.viewer.is_none() {
            self.viewer = Some(common::ok("reopen", self.doc.open_viewer_3d(1, 0, &Limits::TEST, &CancelToken::new()))?);
        }
        Ok(self.viewer.as_mut().expect("just opened"))
    }

    /// The trial's own live scenes: the process's count without what earlier trials left.
    fn live(&self) -> usize {
        reader_3d::live_scenes().saturating_sub(self.live_baseline)
    }

    fn view_index(&self) -> Option<usize> {
        self.viewer.as_ref().and_then(|v| v.current_view())
    }

    fn view_snap(&self) -> Snap {
        snap(self.viewer.as_ref().expect("a viewer action left one open"), self.live())
    }

    fn reply_view(&self, render: Option<RenderSnap>) -> Reply {
        Reply::View { snap: Box::new(self.view_snap()), view: self.view_index(), render, error: String::new() }
    }

    fn reply_view_error(&self, error: String) -> Reply {
        Reply::View { snap: Box::new(self.view_snap()), view: self.view_index(), render: None, error }
    }
}

fn goto(viewer: &mut Viewer3D, target: GoTo3DViewTarget, bug: bool) -> Option<usize> {
    let target = with_bug(bug, &target);
    viewer.goto_3d_view(&target)
}

fn target(index: u8) -> GoTo3DViewTarget {
    match index {
        0 => GoTo3DViewTarget::First,
        1 => GoTo3DViewTarget::Last,
        2 => GoTo3DViewTarget::Next,
        3 => GoTo3DViewTarget::Prev,
        4 => GoTo3DViewTarget::Default,
        5 => GoTo3DViewTarget::Index(0),
        6 => GoTo3DViewTarget::Index(2),
        7 => GoTo3DViewTarget::Name("top".into()),
        8 => GoTo3DViewTarget::Name("missing".into()),
        _ => GoTo3DViewTarget::Direct(Box::new(
            ViewSpec::new("inline").with_camera([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -5.0], Some(5.0)).with_projection(Projection::Perspective { fov_deg: 50.0, binding: reader_3d::OrthoBinding::Width }),
        )),
    }
}

/// The phones' C interface over the same bytes: page query, decode, zero-copy getters, the
/// document closed before the scene, state changes and a software frame, then a leak check. The
/// document the app itself holds is untouched (a second open, as a second process would have).
fn ffi_lifecycle(bytes: &[u8], dir: &std::path::Path, live_baseline: usize) -> Result<(), Failure> {
    use reader::{
        Reader3DCamera, Reader3DRenderStats, ReaderPageModel3D, ReaderStatus, READER_RENDER_BGRX,
        READER_RENDER_RGBX,
    };
    use std::ffi::CString;
    use std::ptr;

    let path = dir.join("ffi-lifecycle.pdf");
    std::fs::write(&path, bytes).map_err(|e| Failure::assert("ffi:write", e.to_string()))?;
    let text = path.to_str().ok_or_else(|| Failure::assert("ffi:path", "not UTF-8"))?;
    let c = CString::new(text).map_err(|_| Failure::assert("ffi:path", "NUL in the path"))?;
    unsafe {
        let mut doc = ptr::null_mut();
        let s = reader::reader_open_path(c.as_ptr(), ptr::null(), 0, &mut doc);
        if s != ReaderStatus::Ok || doc.is_null() {
            return Err(Failure::assert("ffi:open", format!("{s:?}")));
        }
        let mut models = [ReaderPageModel3D::default(); 1];
        let n = reader::reader_page_models_3d(doc, 1, models.as_mut_ptr(), models.len());
        expect_eq!("ffi:models", n, 1);
        let mut scene = ptr::null_mut();
        let s = reader::reader_3d_open(doc, 1, 0, ptr::null(), &mut scene);
        if s != ReaderStatus::Ok || scene.is_null() {
            let why = std::ffi::CStr::from_ptr(reader::reader_last_error()).to_string_lossy().into_owned();
            return Err(Failure::assert("ffi:open-scene", format!("{s:?}: {why}")));
        }
        // The app's tab-close order: the document can go first; the scene keeps working.
        reader::reader_close(doc);
        fn filled(what: &'static str, ptr: *const u8, n: usize) -> Result<(), Failure> {
            if ptr.is_null() || n == 0 { Err(Failure::assert(what, format!("empty ({n} items)"))) } else { Ok(()) }
        }
        let (mut nv, mut ni, mut nd, mut nm, mut nn, mut nw, mut ns) = (0usize, 0, 0, 0, 0, 0, 0);
        filled("ffi:vertices", reader::reader_3d_vertices(scene, &mut nv).cast(), nv)?;
        filled("ffi:indices", reader::reader_3d_indices(scene, &mut ni).cast(), ni)?;
        filled("ffi:draws", reader::reader_3d_draws(scene, &mut nd).cast(), nd)?;
        filled("ffi:materials", reader::reader_3d_materials(scene, &mut nm).cast(), nm)?;
        filled("ffi:nodes", reader::reader_3d_nodes(scene, &mut nn).cast(), nn)?;
        filled("ffi:views", reader::reader_3d_views(scene, &mut nw).cast(), nw)?;
        filled("ffi:strings", reader::reader_3d_strings(scene, &mut ns), ns)?;
        let mut cam = Reader3DCamera::default();
        if reader::reader_3d_camera(scene, &mut cam) != ReaderStatus::Ok || cam.projection.iter().any(|v| !v.is_finite()) {
            return Err(Failure::assert("ffi:camera", "no finite projection"));
        }
        if reader::reader_3d_orbit(scene, 12.0, -8.0) != ReaderStatus::Ok
            || reader::reader_3d_set_view(scene, 0, 0, ptr::null(), 0) != ReaderStatus::Ok
        {
            return Err(Failure::assert("ffi:state", "orbit or view failed"));
        }
        let mut pixels = vec![0u8; 32 * 32 * 4];
        for flags in [0, READER_RENDER_RGBX, READER_RENDER_BGRX] {
            let mut stats = Reader3DRenderStats::default();
            let s = reader::reader_3d_render_software(scene, 32, 32, flags, pixels.as_mut_ptr(), 128, pixels.len(), ptr::null(), &mut stats);
            if s != ReaderStatus::Ok || stats.non_finite_depth != 0 || stats.hash == 0 {
                return Err(Failure::assert("ffi:render", format!("flags {flags}: {s:?}")));
            }
        }
        reader::reader_3d_free(scene);
        let live = reader::reader_3d_live_scenes();
        if live != live_baseline {
            return Err(Failure::assert("ffi:scene-released", format!("{live} scenes alive after free, {live_baseline} before the trial")));
        }
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

fn probe(bytes: &[u8], bug: bool, dir: &std::path::Path, live_baseline: usize) -> Result<(), Failure> {
    let doc = common::ok("probe-open", Document::from_bytes(bytes.to_vec(), None))?;
    let info = doc.models_3d(1);
    if info.len() != 1 {
        return Err(Failure::assert("probe:one-model", format!("{} models", info.len())));
    }
    let info = &info[0];
    expect_eq!("probe:views", info.views.len(), 3);
    expect_eq!("probe:default-view", info.default_view, Some(0));
    expect_eq!("probe:interactive", info.interactive, false);
    expect_eq!("probe:toolbar", info.activation.toolbar, false);
    expect_eq!("probe:nav-panel", info.activation.navigation_panel, true);
    let units = info.units.as_ref().ok_or_else(|| Failure::assert("probe:units", "no /3DU units"))?;
    if units.label != "mm" || (units.scale() - 0.001).abs() > 1e-12 {
        return Err(Failure::assert("probe:units", format!("{:?}", units)));
    }
    for (got, want) in info.view_box.iter().zip([-90.0, -90.0, 90.0, 90.0]) {
        if (got - want).abs() > 1e-9 {
            return Err(Failure::assert("probe:view-box", format!("{:?}", info.view_box)));
        }
    }
    ffi_lifecycle(bytes, dir, live_baseline)?;
    let mut viewer = common::ok("probe-viewer", doc.open_viewer_3d(1, 0, &Limits::TEST, &CancelToken::new()))?;
    if viewer.current_view() != Some(0) {
        return Err(Failure::assert("probe:default-view-applied", format!("{:?}", viewer.current_view())));
    }
    let initial = viewer.c2w();
    if viewer.goto_3d_view(&GoTo3DViewTarget::Index(0)) != Some(0) {
        return Err(Failure::assert("probe:first", "index 0 did not apply"));
    }
    let prev = with_bug(bug, &GoTo3DViewTarget::Prev);
    let got = viewer.goto_3d_view(&prev);
    if got != Some(2) {
        return Err(Failure::assert("probe:goto-previous-wraps", format!("previous gave {got:?}, wanted Some(2)")));
    }
    if viewer.goto_3d_view(&GoTo3DViewTarget::Direct(Box::new(ViewSpec::new("direct")))).is_some() {
        return Err(Failure::assert("probe:direct", "a direct view is not a /VA index"));
    }
    if viewer.goto_3d_view(&GoTo3DViewTarget::Next).is_some() || viewer.c2w() != initial {
        return Err(Failure::assert("probe:next-after-direct", "next after a direct view is the default"));
    }
    if viewer.goto_3d_view(&GoTo3DViewTarget::Name("top".into())) != Some(1) {
        return Err(Failure::assert("probe:name", "top did not resolve"));
    }
    if viewer.goto_3d_view(&GoTo3DViewTarget::Name("missing".into())).is_some() {
        return Err(Failure::assert("probe:missing-name", "a missing name applied a view"));
    }
    if viewer.goto_3d_view(&GoTo3DViewTarget::Index(1)) != Some(1) {
        return Err(Failure::assert("probe:index", "index 1 did not apply"));
    }
    viewer.reset();
    if viewer.c2w() != initial || viewer.cross_sections().len() != 1 {
        return Err(Failure::assert("probe:reset", "reset did not restore the default view exactly"));
    }
    let links0 = link_snaps(&doc, 0);
    if links0.is_empty() || links0[0].target_page != Some(1) || links0[0].target_annot != Some(0) {
        return Err(Failure::assert("probe:goto-link", format!("{links0:?}")));
    }
    let links1 = link_snaps(&doc, 1);
    if links1.is_empty() || links1[0].target_page != Some(1) || links1[0].target_annot != Some(0) {
        return Err(Failure::assert("probe:goto-link-page-1", format!("{links1:?}")));
    }
    Ok(())
}

struct ModelsHost;

impl Host for ModelsHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let dir = common::trial_dir(ctx, "pdf3d")?;
        let live_baseline = reader_3d::live_scenes();
        let bytes = pdf_fixture();
        probe(&bytes, ctx.bug.as_deref() == Some(BUG), &dir, live_baseline)?;
        let doc = common::ok("open", Document::from_bytes(bytes.clone(), None))?;
        let viewer = common::ok("viewer", doc.open_viewer_3d(1, 0, &Limits::TEST, &CancelToken::new()))?;
        let original_hash = return_hash(&viewer);
        Ok(App { bytes, doc, viewer: Some(viewer), original_hash, bug: ctx.bug.as_deref() == Some(BUG), dir, live_baseline })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let bug = app.bug;
        match action.kind {
            0 => Ok(Reply::Decode(decode_report(action.a as u8, action.b as u32))),
            1..=7 => {
                let result: Result<Option<RenderSnap>, String> = {
                    let viewer = app.viewer()?;
                    let step: Result<(), String> = match action.kind {
                        1 => {
                            viewer.orbit((action.a as f64).to_radians(), (action.b as f64).to_radians());
                            Ok(())
                        }
                        2 => {
                            viewer.pan(action.a as f64, action.b as f64);
                            Ok(())
                        }
                        3 => {
                            viewer.zoom(1.0 + action.a as f64 / 100.0);
                            Ok(())
                        }
                        4 => {
                            goto(viewer, target(action.a as u8), bug);
                            Ok(())
                        }
                        5 => {
                            viewer.reset();
                            Ok(())
                        }
                        6 => {
                            let modes = [RenderMode::Solid, RenderMode::SolidWireframe, RenderMode::Transparent, RenderMode::Wireframe, RenderMode::BoundingBox, RenderMode::Vertices, RenderMode::Illustration, RenderMode::SolidOutline, RenderMode::HiddenWireframe, RenderMode::ShadedWireframe];
                            viewer.set_render_mode(modes[(action.a as usize) % modes.len()]);
                            Ok(())
                        }
                        _ => {
                            let schemes = [LightingScheme::Artwork, LightingScheme::None, LightingScheme::White, LightingScheme::Day, LightingScheme::Night, LightingScheme::Hard, LightingScheme::Cad, LightingScheme::Headlamp, LightingScheme::Cube];
                            viewer.set_lighting(schemes[(action.a as usize) % schemes.len()]);
                            Ok(())
                        }
                    };
                    step.map(|()| if action.kind == 7 && action.b > 0 { render_snap(viewer, action.b as u32).ok() } else { None })
                };
                match result {
                    Ok(render) => Ok(app.reply_view(render)),
                    Err(e) => Ok(app.reply_view_error(e)),
                }
            }
            8 => {
                {
                    let viewer = app.viewer()?;
                    let name = if action.a % 2 == 0 { "CubeNode" } else { "CubeRoot" };
                    if let Some(i) = viewer.node_index(name) {
                        let visible = viewer.node_visible(i).unwrap_or(true);
                        viewer.set_node_visible(i, !visible);
                    }
                }
                Ok(app.reply_view(None))
            }
            9 => {
                {
                    let viewer = app.viewer()?;
                    if action.a == 0 {
                        viewer.set_cross_sections(Vec::new());
                    } else {
                        let axis = [Vec3::X, Vec3::Y, Vec3::Z][(action.a as usize - 1) % 3];
                        viewer.add_cross_section(CrossSection::new(Vec3::ZERO, axis));
                    }
                }
                Ok(app.reply_view(None))
            }
            10 => {
                {
                    let viewer = app.viewer()?;
                    viewer.set_viewport(action.a.max(1) as f64, action.b.max(1) as f64);
                }
                Ok(app.reply_view(None))
            }
            11 => {
                let result = {
                    let viewer = app.viewer()?;
                    render_snap(viewer, action.a.max(16) as u32)
                };
                match result {
                    Ok(r) => Ok(app.reply_view(Some(r))),
                    Err(e) => Ok(app.reply_view_error(e)),
                }
            }
            12 => Ok(Reply::Save(save_doc(&app.bytes, action.a as u8, app.original_hash))),
            13 => {
                reader_core::trim_caches(true);
                Ok(Reply::Ack { live: app.live() })
            }
            14 => {
                app.viewer = None;
                Ok(Reply::Ack { live: app.live() })
            }
            15 => {
                app.viewer = Some(common::ok("reopen", app.doc.open_viewer_3d(1, 0, &Limits::TEST, &CancelToken::new()))?);
                Ok(Reply::Ack { live: app.live() })
            }
            _ => {
                let req = RenderRequest::page(1, action.a.max(1) as f32 / 300.0);
                let bm = common::ok("page-render", app.doc.render(&req, &CancelToken::new()))?;
                let non_white = bm.data.as_chunks::<4>().0.iter().filter(|p| p[..3] != [255, 255, 255]).count() as u64;
                Ok(Reply::Poster { non_white, error: String::new() })
            }
        }
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Value> {
        let models: usize = (0..app.doc.page_count()).map(|p| app.doc.models_3d(p).len()).sum();
        Some(json!({ "live": app.live(), "pages": app.doc.page_count(), "models": models }))
    }

    fn close(&self, app: App, _ctx: &HostCtx) {
        let dir = app.dir.clone();
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn return_hash(viewer: &Viewer3D) -> u64 {
    hash_scene(viewer.scene())
}

/// The fixture's /VA views.
const VIEWS: usize = 3;

#[derive(Serialize)]
pub struct State {
    pages: usize,
    models: usize,
    /// Live scenes this trial's viewer holds: one while it is open, none after a release.
    scenes: usize,
    /// The /VA view the viewer is on, when its last view came from /VA.
    view: Option<usize>,
}

/// Where a GoTo3DView target leaves the viewer from the view it is on: None where its last view
/// came from the default or a /3DD view, and unchanged where the target names nothing (a missing
/// /VA name is not an error). The wrap arithmetic is the machine's own.
fn stepped_view(current: Option<usize>, target: u8) -> Option<usize> {
    match target {
        0 => Some(0),
        1 => VIEWS.checked_sub(1),
        2 => current.map(|i| (i + 1) % VIEWS),
        3 => current.map(|i| (i + VIEWS - 1) % VIEWS),
        4 => None,
        5 => Some(0),
        6 => Some(2),
        7 => Some(1),
        8 => current,
        _ => None,
    }
}

pub struct Pdf3dTest;

impl Test for Pdf3dTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "pdf3d".into(),
            description: Some("3D PDFs: synthetic U3D/PRC decodes and mutations, the viewer's camera and GoTo3DView, posterless rendering, save preservation and scene lifetime".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ModelsHost)
    }

    fn state(&self) -> State {
        State { pages: 2, models: 1, scenes: 1, view: Some(0) }
    }

    fn choices(&self, _w: &World<'_, State>) -> Vec<Choice<Action>> {
        fn act(kind: i32, a: GenDesc, b: GenDesc) -> GenDesc {
            g::object([("kind", g::constant(kind)), ("a", a), ("b", b)])
        }
        vec![
            Choice::generated("decode", act(0, g::int(0, 10), g::int(0, 40))).weight(8),
            Choice::generated("orbit", act(1, g::int(-180, 180), g::int(-180, 180))).weight(4),
            Choice::generated("pan", act(2, g::int(-40, 40), g::int(-40, 40))).weight(4),
            Choice::generated("zoom", act(3, g::int(-40, 100), g::constant(0))).weight(4),
            Choice::generated("goto", act(4, g::int(0, 9), g::constant(0))).weight(6),
            Choice::generated("reset", act(5, g::constant(0), g::constant(0))).weight(3),
            Choice::generated("render-mode", act(6, g::int(0, 9), g::constant(0))).weight(3),
            Choice::generated("lighting", act(7, g::int(0, 8), g::constant(0))).weight(3),
            Choice::generated("toggle-node", act(8, g::int(0, 1), g::constant(0))).weight(2),
            Choice::generated("cross-section", act(9, g::int(0, 3), g::constant(0))).weight(2),
            Choice::generated("resize", act(10, g::int(16, 256), g::int(16, 256))).weight(2),
            Choice::generated("software-render", act(11, g::int(24, 96), g::constant(0))).weight(5),
            Choice::generated("save", act(12, g::int(0, 2), g::constant(0))).weight(4),
            Choice::generated("trim", act(13, g::constant(0), g::constant(0))).weight(2),
            Choice::generated("release", act(14, g::constant(0), g::constant(0))).weight(1),
            Choice::generated("reopen", act(15, g::constant(0), g::constant(0))).weight(2),
            Choice::generated("page-render", act(16, g::int(75, 300), g::constant(0))).weight(3),
        ]
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        match action.kind {
            // Every viewer action opens the viewer if a release dropped it: a fresh one starts on
            // the resolved default view, /VA 0.
            1..=11 => {
                if s.scenes == 0 {
                    s.scenes = 1;
                    s.view = Some(0);
                }
                match action.kind {
                    4 => s.view = stepped_view(s.view, action.a as u8),
                    5 => s.view = None,
                    _ => {}
                }
            }
            14 => {
                s.scenes = 0;
                s.view = Some(0);
            }
            15 => {
                s.scenes = 1;
                s.view = Some(0);
            }
            _ => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let a: Action = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match (a.kind, reply) {
            (0, Reply::Decode(r)) => check_decode(a.a as u8, &r),
            (_, Reply::View { snap, render, view, error }) => {
                if !error.is_empty() {
                    return Err(Failure::assert("view-error", error));
                }
                expect_eq!("view-index", view, w.state.view);
                expect_eq!("snapshot-view", snap.view, view);
                check_snap(&snap)?;
                if let Some(r) = render {
                    expect_eq!("render-hash-deterministic", r.hash, r.hash2);
                    expect_eq!("render-finite-depth", r.non_finite, 0);
                }
                Ok(())
            }
            (12, Reply::Save(r)) => {
                if !r.ok {
                    return Err(Failure::assert("save", r.error));
                }
                if r.pages == 0 {
                    return Err(Failure::assert("save-pages", "the saved document has no pages"));
                }
                if a.a != 2 && r.stream_bytes.is_empty() {
                    return Err(Failure::assert("save-models", format!("{} pages, {} models", r.pages, r.stream_bytes.len())));
                }
                for h in &r.hashes {
                    if *h != r.original_hash {
                        return Err(Failure::assert("save-scene-preserved", "a saved model decoded differently"));
                    }
                }
                match a.a {
                    2 => {
                        if !r.links.is_empty() {
                            return Err(Failure::assert("save-no-dangling-3d-link", format!("{:?}", r.links)));
                        }
                    }
                    _ => {
                        if r.links.is_empty() {
                            return Err(Failure::assert("save-3d-links", "the link was lost"));
                        }
                        for l in &r.links {
                            let Some(p) = l.target_page else { return Err(Failure::assert("save-link-target", format!("{l:?}"))) };
                            if p >= r.pages || l.target_annot != Some(0) {
                                return Err(Failure::assert("save-link-target", format!("{l:?} of {} pages", r.pages)));
                            }
                        }
                    }
                }
                Ok(())
            }
            (16, Reply::Poster { non_white, error }) => {
                if !error.is_empty() {
                    return Err(Failure::assert("page-render", error));
                }
                if non_white == 0 {
                    return Err(Failure::assert("poster-drawn", "a posterless 3D page drew nothing"));
                }
                Ok(())
            }
            (_, Reply::Ack { live }) => {
                if a.kind == 14 && live != 0 {
                    return Err(Failure::assert("scene-released", format!("{live} scenes alive after the viewer dropped")));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let value = w.snapshot(HOST).ok_or_else(|| Failure::assert("pdf3d/snapshot", "the host has no snapshot"))?;
        expect_eq!("pdf3d/pages", value.get("pages").and_then(Value::as_u64), Some(s.pages as u64));
        expect_eq!("pdf3d/models", value.get("models").and_then(Value::as_u64), Some(s.models as u64));
        expect_eq!("pdf3d/live-scenes", value.get("live").and_then(Value::as_u64), Some(s.scenes as u64));
        Ok(())
    }
}

fn check_snap(s: &Snap) -> Result<(), Failure> {
    if s.c2w.iter().any(|v| !v.is_finite()) {
        return Err(Failure::assert("c2w-finite", format!("{:?}", s.c2w)));
    }
    let rows = [Vec3::new(s.c2w[0], s.c2w[1], s.c2w[2]), Vec3::new(s.c2w[3], s.c2w[4], s.c2w[5]), Vec3::new(s.c2w[6], s.c2w[7], s.c2w[8])];
    for (i, r) in rows.iter().enumerate() {
        if (r.length() - 1.0).abs() > 1e-6 {
            return Err(Failure::assert("c2w-unit", format!("row {i} length {}", r.length())));
        }
    }
    for i in 0..3 {
        for j in i + 1..3 {
            if rows[i].dot(rows[j]).abs() > 1e-6 {
                return Err(Failure::assert("c2w-orthogonal", format!("{i}.{j} = {}", rows[i].dot(rows[j]))));
            }
        }
    }
    let det = rows[0].dot(rows[1].cross(rows[2]));
    if (det.abs() - 1.0).abs() > 1e-6 {
        return Err(Failure::assert("c2w-determinant", format!("{det}")));
    }
    if !s.distance.is_finite() || s.distance <= 0.0 {
        return Err(Failure::assert("camera-distance", format!("{}", s.distance)));
    }
    if !s.near.is_finite() || !s.far.is_finite() || s.far <= s.near {
        return Err(Failure::assert("camera-clip", format!("{} .. {}", s.near, s.far)));
    }
    if s.projection == "perspective" {
        let fov = s.fov.unwrap_or(0.0);
        if !(fov > 0.0 && fov < 180.0) {
            return Err(Failure::assert("camera-fov", format!("{fov}")));
        }
    }
    let eye = Vec3::new(s.eye[0], s.eye[1], s.eye[2]);
    let target = Vec3::new(s.target[0], s.target[1], s.target[2]);
    let forward = Vec3::new(s.forward[0], s.forward[1], s.forward[2]);
    if (target - forward * s.distance - eye).length() > 1e-6 {
        return Err(Failure::assert("camera-pose", "eye != target - forward*distance"));
    }
    if !eye.is_finite() || !target.is_finite() || !forward.is_finite() {
        return Err(Failure::assert("camera-finite", "a camera vector is not finite"));
    }
    if s.width <= 0.0 || s.height <= 0.0 {
        return Err(Failure::assert("viewport", format!("{}x{}", s.width, s.height)));
    }
    Ok(())
}

fn check_decode(kind: u8, r: &DecodeReply) -> Result<(), Failure> {
    if r.panic {
        return Err(Failure::assert("decode-no-panic", format!("kind {kind}")));
    }
    if r.ok {
        if !r.finite {
            return Err(Failure::assert("decode-finite", format!("kind {kind} hash {}", r.hash)));
        }
        if !r.deterministic {
            return Err(Failure::assert("decode-deterministic", format!("kind {kind}")));
        }
        if r.vertices > Limits::TEST.max_vertices || r.triangles > Limits::TEST.max_triangles || r.nodes > u64::from(Limits::TEST.max_nodes) {
            return Err(Failure::assert("decode-caps", format!("{r:?}")));
        }
    }
    match kind {
        0 | 1 if !r.ok => Err(Failure::assert("decode-valid", format!("kind {kind}: {}", r.code))),
        0 => {
            if r.vertices < 8 || r.triangles != 12 || r.nodes < 2 {
                return Err(Failure::assert("decode-cube", format!("{r:?}")));
            }
            Ok(())
        }
        1 => {
            if r.triangles != 1 || r.meshes != 1 {
                return Err(Failure::assert("decode-prc", format!("{r:?}")));
            }
            Ok(())
        }
        2..=6 if r.ok => Err(Failure::assert("decode-must-fail", format!("kind {kind} decoded"))),
        _ => Ok(()),
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Pdf3dTest)]
}
