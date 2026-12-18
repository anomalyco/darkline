//! 3D models through the C interface: the page query, the record layouts Kotlin and Swift read,
//! a decoded scene's zero-copy getters, the camera, the software fallback, and the lifecycle the
//! apps rely on (close the document, keep the scene, free it, no live scene left).

use super::open;
use reader::*;
use std::ptr;

// ---- A U3D cube (the format's simplest valid scene) and a one-page PDF around it ---------------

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

fn node(kind: u32, name: &str, parent: &str, tail: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes(name));
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&str_bytes(parent));
    for v in identity() {
        data.extend_from_slice(&v.to_le_bytes());
    }
    data.extend_from_slice(tail);
    block(kind, data)
}

fn header(rest: usize) -> Vec<u8> {
    let total = 12 + 24 + rest;
    let mut data = Vec::new();
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&0i16.to_le_bytes());
    data.extend_from_slice(&0x04u32.to_le_bytes());
    data.extend_from_slice(&(total as u32).to_le_bytes());
    data.extend_from_slice(&(total as u64).to_le_bytes());
    data.extend_from_slice(&106u32.to_le_bytes());
    block(FILE_HEADER, data)
}

fn u3d(blocks: &[Vec<u8>]) -> Vec<u8> {
    let rest: usize = blocks.iter().map(|b| b.len()).sum();
    let mut out = header(rest);
    for b in blocks {
        out.extend_from_slice(b);
    }
    out
}

fn shading_desc() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn mesh_decl() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes("CubeMesh"));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    for n in [12u32, 8, 0, 0, 0, 0] {
        data.extend_from_slice(&n.to_le_bytes());
    }
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&shading_desc());
    data.extend_from_slice(&8u32.to_le_bytes());
    data.extend_from_slice(&8u32.to_le_bytes());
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

fn base_mesh() -> Vec<u8> {
    let positions = [
        [-1.0f32, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let faces = [[4u32, 5, 6], [4, 6, 7], [1, 0, 3], [1, 3, 2], [0, 4, 7], [0, 7, 3], [5, 1, 2], [5, 2, 6], [0, 1, 5], [0, 5, 4], [3, 7, 6], [3, 6, 2]];
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes("CubeMesh"));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&12u32.to_le_bytes());
    data.extend_from_slice(&8u32.to_le_bytes());
    for _ in 0..4 {
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    for p in positions {
        for v in p {
            data.extend_from_slice(&v.to_le_bytes());
        }
    }
    for idx in faces {
        data.extend_from_slice(&0u32.to_le_bytes());
        for c in idx {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    block(BASE, data)
}

fn shader() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes("CubeShader"));
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0.5f32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0x604u32.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&str_bytes("CubeMat"));
    block(SHADER, data)
}

fn material() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&str_bytes("CubeMat"));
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

fn u3d_cube() -> Vec<u8> {
    let model_node = node(MODEL, "CubeNode", "CubeRoot", &{
        let mut tail = str_bytes("CubeMesh");
        tail.extend_from_slice(&3u32.to_le_bytes());
        tail
    });
    u3d(&[
        chain("CubeRoot", 0, &[node(GROUP, "CubeRoot", "", &[])]),
        chain("CubeNode", 0, &[model_node]),
        chain("CubeMesh", 1, &[mesh_decl(), shader(), material()]),
        base_mesh(),
    ])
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

fn stream(data: &[u8], dict: &str) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// One page: a 3D annotation at place 0 and a `GoTo3DView` link to its first view.
fn fixture() -> Vec<u8> {
    fixture_with("")
}

/// `fixture`, with `bg` (a `/BG` entry, or empty) in the view.
fn fixture_with(bg: &str) -> Vec<u8> {
    let view = format!(
        "<</Type/3DView/XN(Iso)/IN(iso)/C2W[1 0 0 0 1 0 0 0 1 0 0 -5]/CO 5/P<</Subtype/P/FOV 45/PS/W/CS/ANF>>/RM<</Subtype/Solid>>/LS<</Subtype/CAD>>{bg}>>"
    );
    pdf(&[
        "<</Type/Catalog/Pages 2 0 R>>".into(),
        "<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>".into(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 300]/Annots[6 0 R 7 0 R]/Contents 5 0 R>>".into(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 300]/Contents 10 0 R>>".into(),
        stream(b"", ""),
        "<</Type/Annot/Subtype/3D/Rect[50 50 250 250]/3DD 8 0 R/3DV 0/3DI false/3DA<</A/XA/D/PI/AIS/L/DIS/U/TB true/NP false>>/P 3 0 R>>".into(),
        "<</Type/Annot/Subtype/Link/Rect[10 10 100 30]/A<</S/GoTo3DView/TA 6 0 R/V 0>>>>".into(),
        stream(&u3d_cube(), "/Type/3D/Subtype/U3D/VA[9 0 R]/DV 0"),
        view.into(),
        stream(b"", ""),
    ])
}

// ---- Layout, as Kotlin reads it and the C header has it ---------------------------------------

#[test]
fn the_abi_and_3d_record_layouts_are_what_the_apps_read() {
    assert_eq!(reader_abi_version(), 51);
    assert_eq!(std::mem::size_of::<ReaderPageModel3D>(), 40);
    assert_eq!(std::mem::size_of::<Reader3DVertex>(), 36);
    assert_eq!(std::mem::size_of::<Reader3DDraw>(), 24);
    assert_eq!(std::mem::size_of::<Reader3DMaterial>(), 76);
    assert_eq!(std::mem::size_of::<Reader3DNode>(), 124);
    assert_eq!(std::mem::size_of::<Reader3DView>(), 16);
    assert_eq!(std::mem::size_of::<Reader3DTexture>(), 24);
    assert_eq!(std::mem::size_of::<Reader3DLight>(), 32);
    assert_eq!(std::mem::size_of::<Reader3DCamera>(), 384);
    assert_eq!(std::mem::size_of::<Reader3DRenderStats>(), 32);
    assert_eq!(std::mem::size_of::<ReaderLink>(), 68);
    // The offsets Kotlin reads at (Native.kt, Document.kt).
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, annot_index), 0);
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, format), 4);
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, activation), 8);
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, flags), 12);
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, view_count), 16);
    assert_eq!(std::mem::offset_of!(ReaderPageModel3D, rect), 24);
    assert_eq!(std::mem::offset_of!(Reader3DVertex, position), 0);
    assert_eq!(std::mem::offset_of!(Reader3DVertex, normal), 12);
    assert_eq!(std::mem::offset_of!(Reader3DVertex, uv), 24);
    assert_eq!(std::mem::offset_of!(Reader3DVertex, color), 32);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, diffuse), 12);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, shininess), 52);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, opacity), 56);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, texture), 60);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, flags), 64);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, name_offset), 68);
    assert_eq!(std::mem::offset_of!(Reader3DMaterial, name_len), 72);
    assert_eq!(std::mem::offset_of!(Reader3DNode, parent), 8);
    assert_eq!(std::mem::offset_of!(Reader3DNode, visible), 12);
    assert_eq!(std::mem::offset_of!(Reader3DNode, opacity), 16);
    assert_eq!(std::mem::offset_of!(Reader3DNode, world), 20);
    assert_eq!(std::mem::offset_of!(Reader3DNode, normal_matrix), 84);
    assert_eq!(std::mem::offset_of!(Reader3DNode, flags), 120);
    assert_eq!(std::mem::offset_of!(Reader3DTexture, flags), 16);
    assert_eq!(std::mem::offset_of!(Reader3DTexture, source_len), 20);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, projection), 64);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, eye), 128);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, target), 144);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, ambient), 160);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, background), 176);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, lights), 192);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, clip_planes), 320);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, near_plane), 352);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, far_plane), 356);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, render_mode), 360);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, lighting), 364);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, light_count), 368);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, clip_count), 372);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, flags), 376);
    assert_eq!(std::mem::offset_of!(Reader3DCamera, active_view), 380);
    assert_eq!(std::mem::offset_of!(Reader3DRenderStats, hash), 24);
    assert_eq!(std::mem::offset_of!(ReaderLink, kind), 32);
    assert_eq!(std::mem::offset_of!(ReaderLink, annot), 36);
    assert_eq!(std::mem::offset_of!(ReaderLink, view_kind), 40);
    assert_eq!(std::mem::offset_of!(ReaderLink, view_index), 44);
    assert_eq!(std::mem::offset_of!(ReaderLink, view_offset), 48);
    assert_eq!(std::mem::offset_of!(ReaderLink, view_len), 52);
    assert_eq!(std::mem::offset_of!(ReaderLink, flags), 56);
    assert_eq!(std::mem::offset_of!(ReaderLink, hint_offset), 60);
    assert_eq!(std::mem::offset_of!(ReaderLink, hint_len), 64);
}

unsafe fn name(strings: *const u8, offset: u32, len: u32) -> String {
    // SAFETY: the scene's string pool and a record's own offset and length.
    unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(strings.add(offset as usize), len as usize)).into_owned() }
}

/// The tests that open scenes take this: `reader_3d_live_scenes` counts the whole process's scenes,
/// so one test's count is only exact while no other test holds a scene.
static SCENES: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn a_page_lists_its_model_and_a_scene_outlives_the_document() {
    let _scenes = SCENES.lock().unwrap_or_else(|e| e.into_inner());
    let (s, d) = open(&fixture());
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        // Count-then-fill: a null array asks the count; page 1 has none.
        assert_eq!(reader_page_models_3d(d, 0, ptr::null_mut(), 0), 1);
        assert_eq!(reader_page_models_3d(d, 1, ptr::null_mut(), 0), 0);
        let mut model = [ReaderPageModel3D::default(); 1];
        assert_eq!(reader_page_models_3d(d, 0, model.as_mut_ptr(), model.len()), 1);
        assert_eq!(model[0].annot_index, 0);
        assert_eq!(model[0].format, READER_3D_U3D);
        assert_eq!(model[0].activation & READER_3D_ACTIVATE_TOOLBAR, READER_3D_ACTIVATE_TOOLBAR);
        assert_eq!(model[0].activation & READER_3D_ACTIVATE_AUTO_START, READER_3D_ACTIVATE_AUTO_START);
        assert_eq!(model[0].flags & READER_3D_FLAG_INTERACTIVE, 0);
        assert_eq!(model[0].view_count, 1);
        assert_eq!((model[0].rect.x0, model[0].rect.y0, model[0].rect.x1, model[0].rect.y1), (50.0, 50.0, 250.0, 250.0));

        // The GoTo3DView link reaches the apps as its own kind, with the annotation and view.
        let mut links = ptr::null_mut();
        assert_eq!(reader_links_open(d, 0, &mut links), ReaderStatus::Ok);
        let mut n = 0;
        let items = reader_links_items(links, &mut n);
        assert_eq!(n, 1);
        let link = *items;
        assert_eq!(link.kind, READER_LINK_GOTO_3D);
        assert_eq!(link.page, 0);
        assert_eq!(link.annot, 0);
        assert_eq!(link.view_kind, READER_LINK_3D_VIEW_INDEX);
        assert_eq!(link.view_index, 0);
        reader_links_free(links);

        // Decode it: the scene's getters are the decoded arena.
        let mut scene = ptr::null_mut();
        assert_eq!(reader_3d_open(d, 0, 0, ptr::null(), &mut scene), ReaderStatus::Ok);
        assert!(!scene.is_null());
        assert!(reader_3d_live_scenes() >= 1);
        let (mut vertices, mut indices, mut draws, mut materials, mut nodes, mut views, mut textures, mut strings) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        assert!(!reader_3d_vertices(scene, &mut vertices).is_null());
        assert!(vertices >= 8, "{vertices} vertices");
        assert!(!reader_3d_indices(scene, &mut indices).is_null());
        assert_eq!(indices % 3, 0);
        assert!(indices >= 36);
        assert!(!reader_3d_draws(scene, &mut draws).is_null());
        assert!(draws >= 1);
        assert!(!reader_3d_materials(scene, &mut materials).is_null());
        assert!(materials >= 1);
        assert!(!reader_3d_nodes(scene, &mut nodes).is_null());
        assert!(nodes >= 2);
        assert!(!reader_3d_views(scene, &mut views).is_null());
        assert_eq!(views, 1);
        assert!(!reader_3d_textures(scene, &mut textures).is_null());
        let pool = reader_3d_strings(scene, &mut strings);
        assert!(!pool.is_null() && strings > 0);
        // The node names and the material name are readable at their offsets.
        let list = std::slice::from_raw_parts(reader_3d_nodes(scene, &mut nodes), nodes);
        let node = list.iter().find(|n| name(pool, n.name_offset, n.name_len) == "CubeNode").expect("the model node");
        assert!(node.flags & READER_3D_NODE_DRAWABLE != 0);
        assert!(node.world.iter().all(|v| v.is_finite()));
        let list = std::slice::from_raw_parts(reader_3d_materials(scene, &mut materials), materials);
        let material = list.first().expect("a material");
        assert!(!name(pool, material.name_offset, material.name_len).is_empty());
        assert!((material.opacity - 1.0).abs() < 1e-6);
        assert!(material.diffuse.iter().all(|v| v.is_finite()));
        let view = *reader_3d_views(scene, &mut views);
        assert_eq!(name(pool, view.name_offset, view.name_len), "Iso");
        assert!(view.flags & READER_3D_VIEW_FLAG_DEFAULT != 0);

        // Wireframe lists are built once, on the first ask.
        let mut edges = 0;
        assert!(!reader_3d_edges(scene, &mut edges).is_null());
        assert!(edges > 0);
        let mut creases = 0;
        assert!(!reader_3d_creases(scene, &mut creases).is_null());

        // The tab-close order: the document goes first, the scene keeps working.
        reader_close(d);

        let mut camera = Reader3DCamera::default();
        assert_eq!(reader_3d_camera(scene, &mut camera), ReaderStatus::Ok);
        assert_eq!(camera.active_view, 0);
        assert!(camera.projection.iter().all(|v| v.is_finite()));
        assert!(camera.near_plane.is_finite() && camera.far_plane > camera.near_plane);
        assert_eq!(reader_3d_resize(scene, 64, 64), ReaderStatus::Ok);
        assert_eq!(reader_3d_orbit(scene, 15.0, 10.0), ReaderStatus::Ok);
        assert_eq!(reader_3d_pan(scene, 4.0, -3.0), ReaderStatus::Ok);
        assert_eq!(reader_3d_zoom(scene, 1.5), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_render_mode(scene, READER_3D_MODE_SOLID_WIREFRAME), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_lighting(scene, READER_3D_LIGHT_DAY), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_node_visible(scene, 0, 0), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_cross_section(scene, READER_3D_AXIS_Z, 0.5), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_cross_section(scene, -1, 0.0), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_view(scene, READER_3D_VIEW_INDEX, 0, ptr::null(), 0), ReaderStatus::Ok);
        assert_eq!(reader_3d_set_view(scene, READER_3D_VIEW_INDEX, 9, ptr::null(), 0), ReaderStatus::InvalidArgument);
        assert_eq!(reader_3d_set_view(scene, READER_3D_VIEW_NAME, 0, c"iso".as_ptr().cast(), 3), ReaderStatus::Ok);
        assert_eq!(reader_3d_reset(scene), ReaderStatus::Ok);
        let mut words = [0u32; 1];
        assert!(reader_3d_node_visibility(scene, words.as_mut_ptr(), words.len()) >= 1);

        // The fallback in every byte order the apps ask for.
        let mut pixels = vec![0u8; 64 * 64 * 4];
        for flags in [0, READER_RENDER_RGBX, READER_RENDER_BGRX] {
            let mut stats = Reader3DRenderStats::default();
            let status = reader_3d_render_software(scene, 64, 64, flags, pixels.as_mut_ptr(), 256, pixels.len(), ptr::null(), &mut stats);
            assert_eq!(status, ReaderStatus::Ok, "flags {flags}");
            assert_eq!((stats.width, stats.height), (64, 64));
            assert_eq!(stats.non_finite_depth, 0);
            assert_ne!(stats.hash, 0);
        }
        // A buffer too small and a bad viewport fail cleanly.
        assert_eq!(reader_3d_render_software(scene, 64, 64, 0, pixels.as_mut_ptr(), 255, pixels.len(), ptr::null(), ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_3d_resize(scene, 0, 64), ReaderStatus::InvalidArgument);
        assert_eq!(reader_3d_zoom(scene, 0.0), ReaderStatus::InvalidArgument);

        reader_3d_free(scene);
        assert_eq!(reader_3d_live_scenes(), 0);
        // Null is safe, and so is a page/annotation that isn't there.
        reader_3d_free(ptr::null_mut());
        assert_eq!(reader_3d_open(ptr::null(), 0, 0, ptr::null(), &mut ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert!(reader_3d_vertices(ptr::null(), &mut 0).is_null());
        assert_eq!(reader_3d_camera(ptr::null(), ptr::null_mut()), ReaderStatus::InvalidArgument);
    }
}

// A view with no `/BG` is not the same as a white one: the camera says so, and an explicit colour
// survives, so an app can draw its own dark-aware ground only when the file names none.
#[test]
fn a_view_without_bg_is_flagged_and_an_explicit_one_keeps_its_colour() {
    let _scenes = SCENES.lock().unwrap_or_else(|e| e.into_inner());
    let cases = [
        ("", false, [1.0, 1.0, 1.0]),
        ("/BG<</Subtype/SC/C[0.2 0.4 0.6]>>", true, [0.2, 0.4, 0.6]),
    ];
    for (bg, has_bg, rgb) in cases {
        let (s, d) = open(&fixture_with(bg));
        assert_eq!(s, ReaderStatus::Ok, "bg {bg:?}");
        unsafe {
            let mut scene = ptr::null_mut();
            assert_eq!(
                reader_3d_open(d, 0, 0, ptr::null(), &mut scene),
                ReaderStatus::Ok
            );
            let mut camera = Reader3DCamera::default();
            assert_eq!(reader_3d_camera(scene, &mut camera), ReaderStatus::Ok);
            assert_eq!(
                camera.flags & READER_3D_CAMERA_NO_BACKGROUND != 0,
                !has_bg,
                "bg {bg:?}"
            );
            for (got, want) in camera.background[..3].iter().zip(rgb) {
                assert!((got - want).abs() < 1e-5, "bg {bg:?}: {got} != {want}");
            }
            reader_3d_free(scene);
            reader_close(d);
        }
    }
}
