//! 3D models through the C interface: a page's `/Subtype /3D` annotations, a decoded scene held
//! as immutable, pointer-free arenas the GPU can read in place, and the camera uniforms the same
//! `reader-3d` viewer hands the desktop and web renderers.
//!
//! Two objects cross: a page query returns fixed 40-byte records copied into the caller's array
//! (count-then-fill, no allocation on a page without 3D), and `reader_3d_open` returns an opaque
//! `Reader3DScene` owning the decoded `Arc<Scene>`, the flattened record arenas, one UTF-8
//! string pool and a `Mutex<Viewer3D>`. Every geometry getter is a pointer into that arena,
//! valid until `reader_3d_free`; a scene is independent of the `ReaderDocument` it came from, so
//! closing the document before freeing the scene is the intended tab-close order.
//!
//! Nothing here is decoded for a document that has no 3D: `reader_page_models_3d` reads
//! dictionaries (core's `Document::models_3d`), and the artwork stream is decoded only in
//! `reader_3d_open`. Every record is `#[repr(C)]` with explicit field order and a size assert,
//! because Kotlin reads them at fixed offsets and Swift reads the generated header's structs.

use crate::*;
use reader_3d::{
    GoTo3DViewTarget, LightingScheme, Limits, Mat4, Projection, RenderMode, Scene, TextureImage,
    Vertex3D, ViewSpec, Viewer3D,
};
use reader_core::pdf3d::{ActivationState, ActivationWhen, Model3DFormat, Model3DInfo};
use std::sync::{Arc, Mutex, OnceLock};

/// The annotation's `/3DD /Subtype` is missing or unrecognised: list it, never decode it.
pub const READER_3D_UNKNOWN: u32 = 0;
/// ECMA-363 U3D.
pub const READER_3D_U3D: u32 = 1;
/// ISO 14739-1 PRC.
pub const READER_3D_PRC: u32 = 2;

/// `/3DA /AIS /L`: live as soon as it is activated.
pub const READER_3D_ACTIVATE_AUTO_START: u32 = 1;
/// `/3DA /TB`: show the toolbar.
pub const READER_3D_ACTIVATE_TOOLBAR: u32 = 2;
/// `/3DA /NP`: show the model-tree panel.
pub const READER_3D_ACTIVATE_NAVIGATION_PANEL: u32 = 4;
/// `/3DA /A /PV`: activate when its page becomes visible.
pub const READER_3D_ACTIVATE_PAGE_VISIBLE: u32 = 8;

/// `/3DI`: the author intended orbit/pan/zoom (not a security boundary).
pub const READER_3D_FLAG_INTERACTIVE: u32 = 1;
/// A usable `/AP /N` poster exists: draw it before the model is ready.
pub const READER_3D_FLAG_HAS_POSTER: u32 = 2;

/// A draw batch indexes `reader_3d_indices`.
pub const READER_3D_DRAW_TRIANGLES: u32 = 1;
/// A draw batch indexes `reader_3d_lines`.
pub const READER_3D_DRAW_LINES: u32 = 2;
/// A draw batch indexes `reader_3d_points`.
pub const READER_3D_DRAW_POINTS: u32 = 4;
/// The scene has a wireframe edge list (`reader_3d_edges`).
pub const READER_3D_DRAW_EDGES: u32 = 8;
/// The scene has a boundary/crease edge list (`reader_3d_creases`).
pub const READER_3D_DRAW_CREASES: u32 = 16;

/// The node has geometry to draw.
pub const READER_3D_NODE_DRAWABLE: u32 = 1;
/// The artwork carries animation for it (ignored: no playback in this version).
pub const READER_3D_NODE_ANIMATED: u32 = 2;

/// The material's shader has lighting disabled: draw its base colour.
pub const READER_3D_MATERIAL_UNLIT: u32 = 1;

/// The view is the annotation's resolved default (`/3DV`, else `/DV`, else the first).
pub const READER_3D_VIEW_FLAG_DEFAULT: u32 = 1;
/// The view names a camera (`/C2W`); without one it shows the artwork's camera.
pub const READER_3D_VIEW_FLAG_HAS_CAMERA: u32 = 2;
/// `/P` is orthographic.
pub const READER_3D_VIEW_FLAG_ORTHOGRAPHIC: u32 = 4;
/// `/NA` overrides nodes.
pub const READER_3D_VIEW_FLAG_NODE_OVERRIDES: u32 = 8;

/// The texture's pixels are sRGB.
pub const READER_3D_TEXTURE_SRGB: u32 = 1;
/// The image carries an alpha channel.
pub const READER_3D_TEXTURE_HAS_ALPHA: u32 = 2;
/// No codec here reads the encoded bytes: the material draws its base colour.
pub const READER_3D_TEXTURE_UNDECODABLE: u32 = 4;

/// The camera's `/P` is orthographic.
pub const READER_3D_CAMERA_ORTHOGRAPHIC: u32 = 1;
/// The file's camera frame is mirrored: the projection negates x.
pub const READER_3D_CAMERA_MIRROR_X: u32 = 2;
/// The view names no `/BG`: the background is white, and an app may draw its own ground instead.
pub const READER_3D_CAMERA_NO_BACKGROUND: u32 = 4;

/// `reader_3d_set_view`'s `kind`: the annotation's default view.
pub const READER_3D_VIEW_DEFAULT: u32 = 0;
/// `/VA`'s first entry.
pub const READER_3D_VIEW_FIRST: u32 = 1;
/// `/VA`'s last entry.
pub const READER_3D_VIEW_LAST: u32 = 2;
/// The next `/VA` entry, wrapping.
pub const READER_3D_VIEW_NEXT: u32 = 3;
/// The previous `/VA` entry, wrapping.
pub const READER_3D_VIEW_PREV: u32 = 4;
/// A 0-based `/VA` index, in `index`.
pub const READER_3D_VIEW_INDEX: u32 = 5;
/// A name matching `/IN` (then `/XN`), in `name`.
pub const READER_3D_VIEW_NAME: u32 = 6;

/// Render modes, ISO 32000 Table 379 in declaration order (`/RM /Subtype`).
pub const READER_3D_MODE_SOLID: u32 = 0;
pub const READER_3D_MODE_SOLID_WIREFRAME: u32 = 1;
pub const READER_3D_MODE_TRANSPARENT: u32 = 2;
pub const READER_3D_MODE_TRANSPARENT_WIREFRAME: u32 = 3;
pub const READER_3D_MODE_BOUNDING_BOX: u32 = 4;
pub const READER_3D_MODE_TRANSPARENT_BOUNDING_BOX: u32 = 5;
pub const READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE: u32 = 6;
pub const READER_3D_MODE_WIREFRAME: u32 = 7;
pub const READER_3D_MODE_SHADED_WIREFRAME: u32 = 8;
pub const READER_3D_MODE_HIDDEN_WIREFRAME: u32 = 9;
pub const READER_3D_MODE_VERTICES: u32 = 10;
pub const READER_3D_MODE_SHADED_VERTICES: u32 = 11;
pub const READER_3D_MODE_ILLUSTRATION: u32 = 12;
pub const READER_3D_MODE_SOLID_OUTLINE: u32 = 13;
pub const READER_3D_MODE_SHADED_ILLUSTRATION: u32 = 14;

/// Lighting schemes, ISO 32000 Table 379 in declaration order (`/LS /Subtype`).
pub const READER_3D_LIGHT_ARTWORK: u32 = 0;
pub const READER_3D_LIGHT_NONE: u32 = 1;
pub const READER_3D_LIGHT_WHITE: u32 = 2;
pub const READER_3D_LIGHT_DAY: u32 = 3;
pub const READER_3D_LIGHT_NIGHT: u32 = 4;
pub const READER_3D_LIGHT_HARD: u32 = 5;
pub const READER_3D_LIGHT_PRIMARY: u32 = 6;
pub const READER_3D_LIGHT_BLUE: u32 = 7;
pub const READER_3D_LIGHT_RED: u32 = 8;
pub const READER_3D_LIGHT_CUBE: u32 = 9;
pub const READER_3D_LIGHT_CAD: u32 = 10;
pub const READER_3D_LIGHT_HEADLAMP: u32 = 11;

/// A cross-section plane perpendicular to X (keeps `x <= position`).
pub const READER_3D_AXIS_X: i32 = 0;
/// Perpendicular to Y.
pub const READER_3D_AXIS_Y: i32 = 1;
/// Perpendicular to Z.
pub const READER_3D_AXIS_Z: i32 = 2;

/// One 3D annotation on a page: its place, what it is, and its page area. Fixed at 40 bytes;
/// no pointers and no `bool`, so Kotlin can read it at fixed offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderPageModel3D {
    /// Its place in the page's `/Annots` (as `reader_document_annots` and the editor count).
    pub annot_index: u32,
    /// READER_3D_UNKNOWN, _U3D or _PRC.
    pub format: u32,
    /// READER_3D_ACTIVATE_* bits (`/3DA` hints, never policy).
    pub activation: u32,
    /// READER_3D_FLAG_* bits.
    pub flags: u32,
    /// `/VA` entries, plus 1 for an inline `/3DV` view; 0 means the default view only.
    pub view_count: u32,
    /// 0.
    pub reserved: u32,
    /// Page space, rotation applied.
    pub rect: ReaderRect,
}

const _: () = assert!(std::mem::size_of::<ReaderPageModel3D>() == 40);
const _: () = assert!(std::mem::align_of::<ReaderPageModel3D>() == 4);

/// One vertex, byte-for-byte `reader_3d::Vertex3D` (36 bytes, no padding): the getter points
/// straight at the scene's buffer, so a Metal `newBufferWithBytesNoCopy` or a GLES
/// `glBufferData` takes the decoded geometry with no copy in between.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DVertex {
    /// Object-space position.
    pub position: [f32; 3],
    /// Unit normal.
    pub normal: [f32; 3],
    /// Texture coordinate; (0,0) is the first texel row in memory.
    pub uv: [f32; 2],
    /// Straight sRGB RGBA.
    pub color: [u8; 4],
}

/// A drawable range in one of the index buffers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DDraw {
    /// First index in the buffer its topology flag names.
    pub first_index: u32,
    /// Number of indices.
    pub index_count: u32,
    /// Index into the materials; `u32::MAX` for none.
    pub material: u32,
    /// Index into the nodes.
    pub node: u32,
    /// READER_3D_DRAW_TRIANGLES, _LINES or _POINTS.
    pub flags: u32,
    /// 0.
    pub reserved: u32,
}

/// A surface material. Colours are linear, 0..1.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DMaterial {
    /// RGB ambient.
    pub ambient: [f32; 3],
    /// RGBA diffuse (alpha included).
    pub diffuse: [f32; 4],
    /// RGB specular.
    pub specular: [f32; 3],
    /// RGB emissive.
    pub emissive: [f32; 3],
    /// Phong exponent.
    pub shininess: f32,
    /// Alpha, 0..1.
    pub opacity: f32,
    /// Index into the textures; `u32::MAX` for none.
    pub texture: u32,
    /// READER_3D_MATERIAL_* bits.
    pub flags: u32,
    /// UTF-8 name into `reader_3d_strings`.
    pub name_offset: u32,
    pub name_len: u32,
}

/// One node instance of the scene graph (depth first, `parent < index`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DNode {
    /// UTF-8 name into `reader_3d_strings`.
    pub name_offset: u32,
    pub name_len: u32,
    /// Parent node index, or -1 for a root.
    pub parent: i32,
    /// Authored visibility, before overrides (1 shown, 0 hidden).
    pub visible: u32,
    /// Authored opacity, 0..1.
    pub opacity: f32,
    /// Column-major node-to-scene transform.
    pub world: [f32; 16],
    /// Column-major inverse-transpose of `world`'s 3x3, for normals.
    pub normal_matrix: [f32; 9],
    /// READER_3D_NODE_* bits.
    pub flags: u32,
}

/// One `/VA` view (`reader_3d_views`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DView {
    /// UTF-8 name into `reader_3d_strings`.
    pub name_offset: u32,
    pub name_len: u32,
    /// READER_3D_VIEW_FLAG_* bits.
    pub flags: u32,
    /// 0.
    pub reserved: u32,
}

/// One encoded texture (`reader_3d_textures`): decode it with `reader_3d_texture_decode`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DTexture {
    /// UTF-8 name into `reader_3d_strings`.
    pub name_offset: u32,
    pub name_len: u32,
    /// Declared width (the encoded header is authoritative once decoded).
    pub width: u32,
    /// Declared height.
    pub height: u32,
    /// READER_3D_TEXTURE_* bits.
    pub flags: u32,
    /// Encoded bytes the scene holds for the decode.
    pub source_len: u32,
}

/// One distant light for a shader (`Reader3DCamera.lights`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DLight {
    /// `xyz` travel direction, `w` unused.
    pub direction: [f32; 4],
    /// `rgb` colour, `w` unused.
    pub color: [f32; 4],
}

/// Everything the GPU needs for one frame, in the same space and order the desktop and web
/// renderers use: column-major matrices, linear colours, the resolved lights, the background and
/// the cross-section planes. `projection * view * node.world * position` is the clip-space
/// vertex, so a shader takes `node.world` and these matrices with no camera math of its own.
/// Metal takes them as `simd_float4x4`; GLES passes them with `GL_FALSE`. Fixed at 384 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reader3DCamera {
    /// World-to-camera (column-major, translation included): pairs with `Reader3DNode.world`,
    /// which is in scene space.
    pub view: [f32; 16],
    /// Camera-to-clip (column-major).
    pub projection: [f32; 16],
    /// Eye in scene space.
    pub eye: [f32; 3],
    /// 0.
    pub pad0: f32,
    /// Orbit pivot in scene space.
    pub target: [f32; 3],
    /// 0.
    pub pad1: f32,
    /// Ambient RGB, alpha unused.
    pub ambient: [f32; 4],
    /// Background RGBA (alpha 0 only for `/3DA /Transparent` posters; white unless the view names
    /// a `/BG`, see `READER_3D_CAMERA_NO_BACKGROUND`).
    pub background: [f32; 4],
    /// Up to four resolved lights (the first of the viewer's eight).
    pub lights: [Reader3DLight; 4],
    /// Up to two clip planes, `[nx, ny, nz, d]`.
    pub clip_planes: [[f32; 4]; 2],
    /// Near plane.
    pub near_plane: f32,
    /// Far plane.
    pub far_plane: f32,
    /// READER_3D_MODE_*.
    pub render_mode: u32,
    /// READER_3D_LIGHT_*.
    pub lighting: u32,
    /// Valid entries in `lights` (at most 4).
    pub light_count: u32,
    /// Valid entries in `clip_planes` (at most 2).
    pub clip_count: u32,
    /// READER_3D_CAMERA_* bits.
    pub flags: u32,
    /// The applied `/VA` index, or `u32::MAX` when the camera was changed since.
    pub active_view: u32,
}

/// What a software render covered, for logs and hash checks.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reader3DRenderStats {
    pub width: u32,
    pub height: u32,
    pub covered_pixels: u32,
    pub dropped_triangles: u32,
    pub non_finite_depth: u32,
    /// 0.
    pub reserved: u32,
    /// FNV-1a over the written bytes: the same scene renders the same hash on every platform.
    pub hash: u64,
}

const _: () = assert!(std::mem::size_of::<Reader3DVertex>() == 36);
const _: () = assert!(std::mem::align_of::<Reader3DVertex>() == 4);
const _: () = assert!(std::mem::size_of::<Reader3DVertex>() == std::mem::size_of::<Vertex3D>());
const _: () = assert!(std::mem::align_of::<Reader3DVertex>() == std::mem::align_of::<Vertex3D>());
const _: () = assert!(std::mem::size_of::<Reader3DDraw>() == 24);
const _: () = assert!(std::mem::size_of::<Reader3DMaterial>() == 76);
const _: () = assert!(std::mem::size_of::<Reader3DNode>() == 124);
const _: () = assert!(std::mem::size_of::<Reader3DView>() == 16);
const _: () = assert!(std::mem::size_of::<Reader3DTexture>() == 24);
const _: () = assert!(std::mem::size_of::<Reader3DLight>() == 32);
const _: () = assert!(std::mem::size_of::<Reader3DCamera>() == 384);
const _: () = assert!(std::mem::align_of::<Reader3DCamera>() == 4);
const _: () = assert!(std::mem::size_of::<Reader3DRenderStats>() == 32);
const _: () = assert!(std::mem::align_of::<Reader3DRenderStats>() == 8);

/// One decoded model. Opaque: every pointer a getter hands out stays valid until
/// `reader_3d_free`, and the scene outlives the `ReaderDocument` it was opened from.
pub struct Reader3DScene {
    scene: Arc<Scene>,
    viewer: Mutex<Viewer3D>,
    draws: Vec<Reader3DDraw>,
    materials: Vec<Reader3DMaterial>,
    nodes: Vec<Reader3DNode>,
    views: Vec<Reader3DView>,
    textures: Vec<Reader3DTexture>,
    strings: Vec<u8>,
    /// Built on the first wireframe getter (it walks every triangle); one building, shared.
    edges: OnceLock<(Vec<u32>, Vec<u32>)>,
    /// Decoded textures, each once; the encoded source stays in the scene for a context loss.
    decoded: Mutex<Vec<Option<TextureImage>>>,
    limits: Limits,
}

fn put(strings: &mut Vec<u8>, name: &str) -> (u32, u32) {
    if name.is_empty() {
        return (strings.len() as u32, 0);
    }
    let offset = strings.len() as u32;
    strings.extend_from_slice(name.as_bytes());
    (offset, name.len() as u32)
}

fn flat4(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for (i, col) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(col);
    }
    out
}

fn flat3(m: [[f32; 3]; 3]) -> [f32; 9] {
    let mut out = [0.0f32; 9];
    for (i, col) in m.iter().enumerate() {
        out[i * 3..i * 3 + 3].copy_from_slice(col);
    }
    out
}

fn world_f32(m: &Mat4) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for (dst, src) in out.iter_mut().zip(m.0) {
        *dst = src as f32;
    }
    out
}

fn model_record(info: &Model3DInfo) -> ReaderPageModel3D {
    let mut activation = 0;
    if info.activation.on_activate == ActivationState::Live {
        activation |= READER_3D_ACTIVATE_AUTO_START;
    }
    if info.activation.toolbar {
        activation |= READER_3D_ACTIVATE_TOOLBAR;
    }
    if info.activation.navigation_panel {
        activation |= READER_3D_ACTIVATE_NAVIGATION_PANEL;
    }
    if info.activation.activate == ActivationWhen::PageVisible {
        activation |= READER_3D_ACTIVATE_PAGE_VISIBLE;
    }
    let mut flags = 0;
    if info.interactive {
        flags |= READER_3D_FLAG_INTERACTIVE;
    }
    if info.has_poster {
        flags |= READER_3D_FLAG_HAS_POSTER;
    }
    let [x0, y0, x1, y1] = info.rect;
    ReaderPageModel3D {
        annot_index: info.annot_index.min(u32::MAX as usize) as u32,
        format: match info.format {
            Model3DFormat::U3d => READER_3D_U3D,
            Model3DFormat::Prc => READER_3D_PRC,
            Model3DFormat::Unknown => READER_3D_UNKNOWN,
        },
        activation,
        flags,
        view_count: (info.views.len() + usize::from(info.default_view_spec.is_some())).min(u32::MAX as usize) as u32,
        reserved: 0,
        rect: ReaderRect { x0, y0, x1, y1 },
    }
}

/// The flattened records and string pool built once, at open.
struct Arena {
    draws: Vec<Reader3DDraw>,
    materials: Vec<Reader3DMaterial>,
    nodes: Vec<Reader3DNode>,
    views: Vec<Reader3DView>,
    textures: Vec<Reader3DTexture>,
    strings: Vec<u8>,
}

/// Build the flattened record arenas once, at open. Names go into one pool, in the same order as
/// their records so Kotlin and Swift read them without a second lookup.
fn arena(scene: &Scene, info: &Model3DInfo) -> Arena {
    let mut strings = Vec::new();
    // The scene's vertices are already Reader3DVertex-shaped; the getter casts the slice.
    let draws = scene
        .parts
        .iter()
        .map(|p| Reader3DDraw {
            first_index: p.first_index,
            index_count: p.index_count,
            material: p.material.unwrap_or(u32::MAX),
            node: p.node,
            flags: match p.topology {
                reader_3d::Topology::Triangles => READER_3D_DRAW_TRIANGLES,
                reader_3d::Topology::Lines => READER_3D_DRAW_LINES,
                reader_3d::Topology::Points => READER_3D_DRAW_POINTS,
            },
            reserved: 0,
        })
        .collect();
    let materials = scene
        .materials
        .iter()
        .map(|m| {
            let (name_offset, name_len) = put(&mut strings, &m.name);
            Reader3DMaterial {
                ambient: m.ambient,
                diffuse: m.diffuse,
                specular: m.specular,
                emissive: m.emissive,
                shininess: m.shininess,
                opacity: m.opacity,
                texture: m.texture.unwrap_or(u32::MAX),
                flags: if m.unlit { READER_3D_MATERIAL_UNLIT } else { 0 },
                name_offset,
                name_len,
            }
        })
        .collect();
    let nodes = scene
        .nodes
        .iter()
        .map(|n| {
            let (name_offset, name_len) = put(&mut strings, &n.name);
            Reader3DNode {
                name_offset,
                name_len,
                parent: n.parent.map_or(-1, |p| p as i32),
                visible: u32::from(n.visible),
                opacity: n.opacity,
                world: world_f32(&n.world),
                normal_matrix: flat3(n.normal_matrix.to_cols_f32()),
                flags: if n.parts.is_empty() { 0 } else { READER_3D_NODE_DRAWABLE },
            }
        })
        .collect();
    let views = info
        .views
        .iter()
        .enumerate()
        .map(|(i, v): (usize, &ViewSpec)| {
            let (name_offset, name_len) = put(&mut strings, &v.name);
            let mut flags = 0;
            if info.default_view == Some(i) {
                flags |= READER_3D_VIEW_FLAG_DEFAULT;
            }
            if v.c2w.is_some() {
                flags |= READER_3D_VIEW_FLAG_HAS_CAMERA;
            }
            if matches!(v.projection, Some(Projection::Orthographic { .. })) {
                flags |= READER_3D_VIEW_FLAG_ORTHOGRAPHIC;
            }
            if !v.node_overrides.is_empty() {
                flags |= READER_3D_VIEW_FLAG_NODE_OVERRIDES;
            }
            Reader3DView { name_offset, name_len, flags, reserved: 0 }
        })
        .collect();
    let textures = scene
        .textures
        .iter()
        .map(|t| {
            let (name_offset, name_len) = put(&mut strings, &t.name);
            let png = t.encoded.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
            let jpeg = t.encoded.starts_with(&[0xFF, 0xD8]);
            let mut flags = READER_3D_TEXTURE_SRGB;
            if png && t.encoded.len() > 25 && matches!(t.encoded[25], 4 | 6) {
                flags |= READER_3D_TEXTURE_HAS_ALPHA;
            }
            if !png && !jpeg {
                flags |= READER_3D_TEXTURE_UNDECODABLE;
            }
            Reader3DTexture {
                name_offset,
                name_len,
                width: t.width,
                height: t.height,
                flags,
                source_len: t.encoded.len().min(u32::MAX as usize) as u32,
            }
        })
        .collect();
    Arena { draws, materials, nodes, views, textures, strings }
}

fn render_mode(mode: u32) -> Option<RenderMode> {
    Some(match mode {
        READER_3D_MODE_SOLID => RenderMode::Solid,
        READER_3D_MODE_SOLID_WIREFRAME => RenderMode::SolidWireframe,
        READER_3D_MODE_TRANSPARENT => RenderMode::Transparent,
        READER_3D_MODE_TRANSPARENT_WIREFRAME => RenderMode::TransparentWireframe,
        READER_3D_MODE_BOUNDING_BOX => RenderMode::BoundingBox,
        READER_3D_MODE_TRANSPARENT_BOUNDING_BOX => RenderMode::TransparentBoundingBox,
        READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE => RenderMode::TransparentBoundingBoxOutline,
        READER_3D_MODE_WIREFRAME => RenderMode::Wireframe,
        READER_3D_MODE_SHADED_WIREFRAME => RenderMode::ShadedWireframe,
        READER_3D_MODE_HIDDEN_WIREFRAME => RenderMode::HiddenWireframe,
        READER_3D_MODE_VERTICES => RenderMode::Vertices,
        READER_3D_MODE_SHADED_VERTICES => RenderMode::ShadedVertices,
        READER_3D_MODE_ILLUSTRATION => RenderMode::Illustration,
        READER_3D_MODE_SOLID_OUTLINE => RenderMode::SolidOutline,
        READER_3D_MODE_SHADED_ILLUSTRATION => RenderMode::ShadedIllustration,
        _ => return None,
    })
}

fn render_mode_index(mode: RenderMode) -> u32 {
    match mode {
        RenderMode::Solid => READER_3D_MODE_SOLID,
        RenderMode::SolidWireframe => READER_3D_MODE_SOLID_WIREFRAME,
        RenderMode::Transparent => READER_3D_MODE_TRANSPARENT,
        RenderMode::TransparentWireframe => READER_3D_MODE_TRANSPARENT_WIREFRAME,
        RenderMode::BoundingBox => READER_3D_MODE_BOUNDING_BOX,
        RenderMode::TransparentBoundingBox => READER_3D_MODE_TRANSPARENT_BOUNDING_BOX,
        RenderMode::TransparentBoundingBoxOutline => READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE,
        RenderMode::Wireframe => READER_3D_MODE_WIREFRAME,
        RenderMode::ShadedWireframe => READER_3D_MODE_SHADED_WIREFRAME,
        RenderMode::HiddenWireframe => READER_3D_MODE_HIDDEN_WIREFRAME,
        RenderMode::Vertices => READER_3D_MODE_VERTICES,
        RenderMode::ShadedVertices => READER_3D_MODE_SHADED_VERTICES,
        RenderMode::Illustration => READER_3D_MODE_ILLUSTRATION,
        RenderMode::SolidOutline => READER_3D_MODE_SOLID_OUTLINE,
        RenderMode::ShadedIllustration => READER_3D_MODE_SHADED_ILLUSTRATION,
    }
}

fn lighting(scheme: u32) -> Option<LightingScheme> {
    Some(match scheme {
        READER_3D_LIGHT_ARTWORK => LightingScheme::Artwork,
        READER_3D_LIGHT_NONE => LightingScheme::None,
        READER_3D_LIGHT_WHITE => LightingScheme::White,
        READER_3D_LIGHT_DAY => LightingScheme::Day,
        READER_3D_LIGHT_NIGHT => LightingScheme::Night,
        READER_3D_LIGHT_HARD => LightingScheme::Hard,
        READER_3D_LIGHT_PRIMARY => LightingScheme::Primary,
        READER_3D_LIGHT_BLUE => LightingScheme::Blue,
        READER_3D_LIGHT_RED => LightingScheme::Red,
        READER_3D_LIGHT_CUBE => LightingScheme::Cube,
        READER_3D_LIGHT_CAD => LightingScheme::Cad,
        READER_3D_LIGHT_HEADLAMP => LightingScheme::Headlamp,
        _ => return None,
    })
}

fn lighting_index(scheme: LightingScheme) -> u32 {
    match scheme {
        LightingScheme::Artwork => READER_3D_LIGHT_ARTWORK,
        LightingScheme::None => READER_3D_LIGHT_NONE,
        LightingScheme::White => READER_3D_LIGHT_WHITE,
        LightingScheme::Day => READER_3D_LIGHT_DAY,
        LightingScheme::Night => READER_3D_LIGHT_NIGHT,
        LightingScheme::Hard => READER_3D_LIGHT_HARD,
        LightingScheme::Primary => READER_3D_LIGHT_PRIMARY,
        LightingScheme::Blue => READER_3D_LIGHT_BLUE,
        LightingScheme::Red => READER_3D_LIGHT_RED,
        LightingScheme::Cube => READER_3D_LIGHT_CUBE,
        LightingScheme::Cad => READER_3D_LIGHT_CAD,
        LightingScheme::Headlamp => READER_3D_LIGHT_HEADLAMP,
    }
}

impl From<reader_3d::Error> for Fail {
    fn from(e: reader_3d::Error) -> Self {
        let status = match e {
            reader_3d::Error::Invalid(_) => ReaderStatus::InvalidPdf,
            reader_3d::Error::Unsupported(_) => ReaderStatus::Unsupported,
            reader_3d::Error::Limit(_) => ReaderStatus::Limit,
            reader_3d::Error::Cancelled => ReaderStatus::Cancelled,
        };
        Fail(status, e.to_string())
    }
}

/// A phone decodes what it can hold: 32 MiB of scene and 1M triangles.
#[cfg(any(target_os = "ios", target_os = "android"))]
fn limits() -> Limits {
    Limits::MOBILE
}

/// A desktop gets the larger budget.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn limits() -> Limits {
    Limits::DESKTOP
}

/// Page `page`'s 3D annotations, in `/Annots` order. Count-then-fill, as
/// `reader_document_annots`: `out_list` null (or 0 capacity) gives the count; a short array is
/// filled up to `capacity`; the total is returned. Dictionaries only: no stream is decoded, and a
/// page with no 3D allocates nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_page_models_3d(document: *const ReaderDocument, page: u32, out_list: *mut ReaderPageModel3D, capacity: usize) -> usize {
    get(0, || {
        let Ok(d) = (unsafe { doc(document) }) else { return 0 };
        let Ok(p) = page_of(d, page) else { return 0 };
        let list: Vec<ReaderPageModel3D> = d.models_3d(p).iter().map(model_record).collect();
        unsafe { crate::edit::copy_out(&list, out_list, capacity) };
        list.len()
    })
}

/// Decode the 3D annotation at place `annot_index` of page `page` (as `reader_page_models_3d`
/// lists it) into a scene, opening on the annotation's resolved default view. Off the main thread;
/// `cancel` may be null. A model past its budget is READER_STATUS_LIMIT; malformed bytes
/// READER_STATUS_INVALID_PDF; a feature this decoder leaves out READER_STATUS_UNSUPPORTED.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_open(
    document: *const ReaderDocument,
    page: u32,
    annot_index: u32,
    cancel: *const ReaderCancel,
    out_scene: *mut *mut Reader3DScene,
) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let out_ptr = unsafe { out_scene.as_mut() }.ok_or_else(|| bad("no scene out pointer"))?;
        *out_ptr = std::ptr::null_mut();
        let token = token(cancel);
        if token.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let index = annot_index as usize;
        if !d.models_3d(p).iter().any(|m| m.annot_index == index) {
            return Err(bad(&format!("page {p} has no 3D annotation at place {annot_index}")));
        }
        let limits = limits();
        let (scene, info) = d.decode_model_3d(p, index, &limits, &token)?;
        if token.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let viewer = reader_core::pdf3d::viewer_for(scene.clone(), &info);
        let arena = arena(&scene, &info);
        let decoded = vec![None; arena.textures.len()];
        let handle = Reader3DScene {
            scene,
            viewer: Mutex::new(viewer),
            draws: arena.draws,
            materials: arena.materials,
            nodes: arena.nodes,
            views: arena.views,
            textures: arena.textures,
            strings: arena.strings,
            edges: OnceLock::new(),
            decoded: Mutex::new(decoded),
            limits,
        };
        *out_ptr = Box::into_raw(Box::new(handle));
        Ok(())
    })
}

/// Free a scene (null does nothing). Every pointer it handed out is invalid afterwards, and any
/// GPU buffer that aliases its arena must be destroyed first: call this after the last command
/// buffer that read it has completed. The document may already be closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_free(scene: *mut Reader3DScene) {
    if !scene.is_null() {
        // SAFETY: a scene from reader_3d_open, freed once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(scene) })));
    }
}

/// Scenes currently alive in this process: 0 when every scene opened has been freed (a leak
/// guard for tests and the apps).
#[unsafe(no_mangle)]
pub extern "C" fn reader_3d_live_scenes() -> usize {
    get(0, reader_3d::live_scenes)
}

/// The scene's vertices (36-byte READER_3D_VERTEX records), valid until `reader_3d_free`. The
/// pointer is the decoded arena itself: no copy is made here.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_vertices(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DVertex {
    get(std::ptr::null(), || {
        let Some(s) = (unsafe { scene.as_ref() }) else { return std::ptr::null() };
        // SAFETY: Reader3DVertex and Vertex3D have identical layout (asserted above), and every
        // bit pattern of f32/u8 is valid.
        let vertices = unsafe { std::slice::from_raw_parts(s.scene.vertices.as_ptr().cast::<Reader3DVertex>(), s.scene.vertices.len()) };
        unsafe { slice_out(vertices, count) }
    })
}

/// Triangle indices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_indices(scene: *const Reader3DScene, count: *mut usize) -> *const u32 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.scene.triangle_indices, count) }))
}

/// Deduplicated triangle edges (wireframe): two indices per edge. Built on the first call, then
/// kept; may take a pass over every triangle for a large model.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_edges(scene: *const Reader3DScene, count: *mut usize) -> *const u32 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.edges().0, count) }))
}

/// Boundary and crease edges (dihedral at least 30 degrees): two indices per edge, built with the
/// edges.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_creases(scene: *const Reader3DScene, count: *mut usize) -> *const u32 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.edges().1, count) }))
}

/// Line indices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_lines(scene: *const Reader3DScene, count: *mut usize) -> *const u32 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.scene.line_indices, count) }))
}

/// Point indices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_points(scene: *const Reader3DScene, count: *mut usize) -> *const u32 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.scene.point_indices, count) }))
}

/// Draw batches (24-byte READER_3D_DRAW records).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_draws(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DDraw {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.draws, count) }))
}

/// Materials (76-byte READER_3D_MATERIAL records).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_materials(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DMaterial {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.materials, count) }))
}

/// Nodes (124-byte READER_3D_NODE records).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_nodes(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DNode {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.nodes, count) }))
}

/// Views (16-byte READER_3D_VIEW records).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_views(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DView {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.views, count) }))
}

/// Textures (24-byte READER_3D_TEXTURE records).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_textures(scene: *const Reader3DScene, count: *mut usize) -> *const Reader3DTexture {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.textures, count) }))
}

/// The UTF-8 bytes every record's name offset is into, valid until `reader_3d_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_strings(scene: *const Reader3DScene, len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { scene.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(&s.strings, len) }))
}

impl Reader3DScene {
    fn edges(&self) -> &(Vec<u32>, Vec<u32>) {
        self.edges.get_or_init(|| reader_3d::scene::edges_from_triangles(&self.scene.triangle_indices, &self.scene.vertices))
    }
}

/// Decode texture `index` to straight RGBA8, once, giving its width, height and total byte count
/// in `out_w`, `out_h` and `out_needed`. With `out_rgba` null (or `capacity` 0) it only reports
/// the size; otherwise at least `needed` bytes must be writable there. The decoded pixels are
/// kept for the scene's life (a GL context loss re-uploads without re-decoding).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_texture_decode(
    scene: *const Reader3DScene,
    tex_index: u32,
    out_w: *mut u32,
    out_h: *mut u32,
    out_rgba: *mut u8,
    capacity: usize,
    out_needed: *mut usize,
) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if let Some(w) = unsafe { out_w.as_mut() } {
            *w = 0;
        }
        if let Some(h) = unsafe { out_h.as_mut() } {
            *h = 0;
        }
        if let Some(n) = unsafe { out_needed.as_mut() } {
            *n = 0;
        }
        let index = tex_index as usize;
        if index >= s.scene.textures.len() {
            return Err(bad(&format!("the scene has {} textures, not index {tex_index}", s.scene.textures.len())));
        }
        let mut cache = s.decoded.lock().unwrap_or_else(|e| e.into_inner());
        if cache[index].is_none() {
            let image = s.scene.textures[index].decode_rgba8(&s.limits).map_err(Fail::from)?;
            cache[index] = Some(image);
        }
        let image = cache[index].as_ref().ok_or_else(|| bad("the texture didn't decode"))?;
        if let Some(w) = unsafe { out_w.as_mut() } {
            *w = image.width;
        }
        if let Some(h) = unsafe { out_h.as_mut() } {
            *h = image.height;
        }
        if let Some(n) = unsafe { out_needed.as_mut() } {
            *n = image.rgba.len();
        }
        if out_rgba.is_null() || capacity == 0 {
            return Ok(());
        }
        if capacity < image.rgba.len() {
            return Err(bad(&format!("room for {} texture bytes, {capacity} given", image.rgba.len())));
        }
        // SAFETY: `capacity` writable bytes at `out_rgba`, the caller's, for this call only.
        unsafe { std::ptr::copy_nonoverlapping(image.rgba.as_ptr(), out_rgba, image.rgba.len()) };
        Ok(())
    })
}

/// Set the viewport size in pixels (the camera's aspect and pan scale).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_resize(scene: *mut Reader3DScene, width: u32, height: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if width == 0 || height == 0 {
            return Err(bad("a viewport needs a width and a height"));
        }
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).set_viewport(f64::from(width), f64::from(height));
        Ok(())
    })
}

/// Orbit by yaw and pitch in degrees (a drag's full height is about 180).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_orbit(scene: *mut Reader3DScene, dyaw_deg: f32, dpitch_deg: f32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if !(dyaw_deg.is_finite() && dpitch_deg.is_finite()) {
            return Err(bad("the orbit angles aren't numbers"));
        }
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).orbit(f64::from(dyaw_deg).to_radians(), f64::from(dpitch_deg).to_radians());
        Ok(())
    })
}

/// Pan by pixels at the pivot's depth.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_pan(scene: *mut Reader3DScene, dx_px: f32, dy_px: f32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if !(dx_px.is_finite() && dy_px.is_finite()) {
            return Err(bad("the pan offset isn't a number"));
        }
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).pan(f64::from(dx_px), f64::from(dy_px));
        Ok(())
    })
}

/// Dolly by a multiplicative factor (greater than 1 moves closer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_zoom(scene: *mut Reader3DScene, factor: f32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if !(factor.is_finite() && factor > 0.0) {
            return Err(bad("a zoom factor must be greater than 0"));
        }
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).zoom(f64::from(factor));
        Ok(())
    })
}

/// Restore the default view, authored node state, solid rendering and no cross-section.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_reset(scene: *mut Reader3DScene) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).reset();
        Ok(())
    })
}

/// Apply a view: `kind` READER_3D_VIEW_*; `index` for INDEX; `name`/`name_len` UTF-8 for NAME
/// (null with 0 for none). An index past `/VA` or a name that resolves to nothing is
/// READER_STATUS_INVALID_ARGUMENT; FIRST/LAST/NEXT/PREV with no views is a no-op.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_set_view(scene: *mut Reader3DScene, kind: u32, index: u32, name: *const u8, name_len: usize) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let mut viewer = s.viewer.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = match kind {
            READER_3D_VIEW_DEFAULT => GoTo3DViewTarget::Default,
            READER_3D_VIEW_FIRST => GoTo3DViewTarget::First,
            READER_3D_VIEW_LAST => GoTo3DViewTarget::Last,
            READER_3D_VIEW_NEXT => GoTo3DViewTarget::Next,
            READER_3D_VIEW_PREV => GoTo3DViewTarget::Prev,
            READER_3D_VIEW_INDEX => {
                let i = index as usize;
                if i >= viewer.views().len() {
                    return Err(bad(&format!("the model has {} views, not index {index}", viewer.views().len())));
                }
                GoTo3DViewTarget::Index(i)
            }
            READER_3D_VIEW_NAME => {
                if name.is_null() || name_len == 0 {
                    return Err(bad("a view name needs its UTF-8 bytes"));
                }
                // SAFETY: `name_len` readable bytes at `name`, the caller's, for this call only.
                let bytes = unsafe { std::slice::from_raw_parts(name, name_len) };
                let text = std::str::from_utf8(bytes).map_err(|_| bad("the view name isn't UTF-8"))?;
                GoTo3DViewTarget::Name(text.to_string())
            }
            _ => return Err(bad(&format!("no view kind {kind}"))),
        };
        let named = matches!(wanted, GoTo3DViewTarget::Name(_));
        if viewer.goto_3d_view(&wanted).is_none() && named {
            return Err(bad("no view has that name"));
        }
        Ok(())
    })
}

/// Replace the render mode (READER_3D_MODE_*).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_set_render_mode(scene: *mut Reader3DScene, mode: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let mode = render_mode(mode).ok_or_else(|| bad(&format!("no render mode {mode}")))?;
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).set_render_mode(mode);
        Ok(())
    })
}

/// Replace the lighting scheme (READER_3D_LIGHT_*); ARTWORK uses the payload's own lights.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_set_lighting(scene: *mut Reader3DScene, scheme: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let scheme = lighting(scheme).ok_or_else(|| bad(&format!("no lighting scheme {scheme}")))?;
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).set_lighting(scheme);
        Ok(())
    })
}

/// Show or hide a node (`visible` 0 hides); its children inherit it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_set_node_visible(scene: *mut Reader3DScene, node_index: u32, visible: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        if node_index as usize >= s.nodes.len() {
            return Err(bad(&format!("the model has {} nodes, not index {node_index}", s.nodes.len())));
        }
        s.viewer.lock().unwrap_or_else(|e| e.into_inner()).set_node_visible(node_index, visible != 0);
        Ok(())
    })
}

/// Set one cross-section plane perpendicular to `axis` (READER_3D_AXIS_X/Y/Z; any negative value
/// turns cross-sections off) at `position_0_1` along the scene's bounds. The side past the plane
/// is removed, so 0 keeps almost nothing and 1 the whole model. This version has no section caps
/// (the cut is hollow).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_set_cross_section(scene: *mut Reader3DScene, axis: i32, position_0_1: f32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let mut viewer = s.viewer.lock().unwrap_or_else(|e| e.into_inner());
        if axis < 0 {
            viewer.set_cross_sections(Vec::new());
            return Ok(());
        }
        let normal = match axis {
            READER_3D_AXIS_X => reader_3d::Vec3::X,
            READER_3D_AXIS_Y => reader_3d::Vec3::Y,
            READER_3D_AXIS_Z => reader_3d::Vec3::Z,
            _ => return Err(bad(&format!("no cross-section axis {axis}"))),
        };
        if !position_0_1.is_finite() {
            return Err(bad("the cross-section position isn't a number"));
        }
        let t = f64::from(position_0_1.clamp(0.0, 1.0));
        let b = s.scene.bounds;
        let (lo, hi) = match axis {
            READER_3D_AXIS_X => (b.min.x, b.max.x),
            READER_3D_AXIS_Y => (b.min.y, b.max.y),
            _ => (b.min.z, b.max.z),
        };
        let (lo, hi) = if lo.is_finite() && hi.is_finite() && hi > lo { (lo, hi) } else { (-1.0, 1.0) };
        let c = lo + (hi - lo) * t;
        let centre = match axis {
            READER_3D_AXIS_X => reader_3d::Vec3::new(c, 0.0, 0.0),
            READER_3D_AXIS_Y => reader_3d::Vec3::new(0.0, c, 0.0),
            _ => reader_3d::Vec3::new(0.0, 0.0, c),
        };
        viewer.set_cross_sections(vec![reader_3d::CrossSection::new(centre, normal)]);
        Ok(())
    })
}

/// The frame's camera, lights, background and clip planes (a 384-byte READER_3D_CAMERA record).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_camera(scene: *const Reader3DScene, out_cam: *mut Reader3DCamera) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let out = unsafe { out_cam.as_mut() }.ok_or_else(|| bad("no camera out pointer"))?;
        let viewer = s.viewer.lock().unwrap_or_else(|e| e.into_inner());
        let f = viewer.frame_uniforms();
        let camera = viewer.camera();
        let bg = viewer.background();
        let mut cam = Reader3DCamera {
            view: flat4(camera.view_matrix().to_cols_f32()),
            projection: flat4(f.projection),
            eye: f.eye,
            pad0: 0.0,
            target: camera.target.to_array().map(|v| v as f32),
            pad1: 0.0,
            ambient: [f.ambient[0], f.ambient[1], f.ambient[2], 0.0],
            background: [bg[0], bg[1], bg[2], viewer.background_alpha()],
            ..Reader3DCamera::default()
        };
        // The viewer carries up to eight lights and eight clip planes; the mobile record is sized
        // for four lights and two planes. `light_count`/`clip_count` say how many entries are
        // valid, so a shader never reads a stale slot.
        let lights = f.light_count.min(4) as usize;
        for (slot, light) in cam.lights.iter_mut().zip(f.lights.iter()).take(lights) {
            *slot = Reader3DLight { direction: light.direction, color: light.color };
        }
        cam.light_count = lights as u32;
        let planes = f.clip_count.min(2) as usize;
        for (slot, plane) in cam.clip_planes.iter_mut().zip(f.clip_planes.iter()).take(planes) {
            *slot = *plane;
        }
        cam.clip_count = planes as u32;
        cam.near_plane = f.near;
        cam.far_plane = f.far;
        cam.render_mode = render_mode_index(viewer.render_mode());
        cam.lighting = lighting_index(viewer.lighting());
        cam.flags = if matches!(camera.projection, Projection::Orthographic { .. }) { READER_3D_CAMERA_ORTHOGRAPHIC } else { 0 }
            | if camera.mirror_x { READER_3D_CAMERA_MIRROR_X } else { 0 }
            | if viewer.background_is_set() { 0 } else { READER_3D_CAMERA_NO_BACKGROUND };
        cam.active_view = viewer.current_view().map_or(u32::MAX, |i| i.min(u32::MAX as usize) as u32);
        *out = cam;
        Ok(())
    })
}

/// The effective visibility of every node, as `ceil(nodes / 32)` `u32` words (bit `i % 32` of
/// word `i / 32` is node `i`; 1 shown, also when every ancestor is). A short `out_vis_flags` is
/// filled up to `len` words; the required word count is returned either way.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_node_visibility(scene: *const Reader3DScene, out_vis_flags: *mut u32, len: usize) -> usize {
    get(0, || {
        let Some(s) = (unsafe { scene.as_ref() }) else { return 0 };
        let viewer = s.viewer.lock().unwrap_or_else(|e| e.into_inner());
        let mut words = vec![0u32; s.nodes.len().div_ceil(32)];
        for i in 0..s.nodes.len() {
            if viewer.node_visible(i as u32).unwrap_or(false) {
                words[i / 32] |= 1 << (i % 32);
            }
        }
        unsafe { crate::edit::copy_out(&words, out_vis_flags, len) };
        words.len()
    })
}

/// Rasterise the current frame in software into `pixels` (rows `stride` bytes apart, `capacity`
/// bytes in all), as the poster fallback and GPU-off path: RGBA8 by default, or
/// READER_RENDER_RGBX / READER_RENDER_BGRX (opaque, background-filled). Off the main thread;
/// `cancel` may be null; `out_stats` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_3d_render_software(
    scene: *const Reader3DScene,
    width: u32,
    height: u32,
    flags: u32,
    pixels: *mut u8,
    stride: usize,
    capacity: usize,
    cancel: *const ReaderCancel,
    out_stats: *mut Reader3DRenderStats,
) -> ReaderStatus {
    call(|| {
        let s = unsafe { scene.as_ref() }.ok_or_else(|| bad("no scene"))?;
        let format = match crate::format(flags)? {
            Format::Rgba => reader_3d::PixelFormat::Rgba8,
            Format::Rgbx => reader_3d::PixelFormat::Rgbx8,
            Format::Bgrx => reader_3d::PixelFormat::Bgrx8,
        };
        let px = unsafe { crate::buffer(pixels, stride, capacity, width, height) }?;
        let token = token(cancel);
        if token.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let stop = || token.is_cancelled();
        let mut viewer = s.viewer.lock().unwrap_or_else(|e| e.into_inner());
        let stats = reader_3d::rasterize(&mut viewer, width, height, format, px, stride, Some(&stop)).map_err(Fail::from)?;
        if let Some(out) = unsafe { out_stats.as_mut() } {
            *out = Reader3DRenderStats {
                width: stats.width,
                height: stats.height,
                covered_pixels: stats.covered_pixels,
                dropped_triangles: stats.dropped_triangles,
                non_finite_depth: stats.non_finite_depth,
                reserved: 0,
                hash: stats.hash,
            };
        }
        Ok(())
    })
}