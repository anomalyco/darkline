//! Cheap CPU-only checks: both shaders parse and validate under naga, the uniform
//! layout the Rust side writes matches the one naga computes for the WGSL, and the
//! vertex layout matches `reader-3d`'s `Vertex3D`.
//!
//! No adapter and no device is opened: CI has no GPU, and a shader that does not
//! validate would be the same failure on any backend.
#![cfg(not(target_arch = "wasm32"))]

use core::mem::{offset_of, size_of};

use reader_render_3d::reader_3d::Vertex3D;
use reader_render_3d::{
    DRAW_SIZE, DRAW_STRIDE, DrawUniforms, FRAME_SIZE, FrameUniforms, GpuLight, VERTEX_ATTRIBUTES,
    VERTEX_STRIDE,
};
use wgpu::naga::{
    self, AddressSpace, ResourceBinding, StructMember, TypeInner,
    valid::{Capabilities, ValidationFlags, Validator},
};

const SHADER: &str = include_str!("../src/shader.wgsl");
const BLIT: &str = include_str!("../src/blit.wgsl");

fn compile(name: &str, source: &str) -> naga::Module {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|error| panic!("{name} does not parse:\n{}", error.emit_to_string(source)));
    // Capabilities::empty(): nothing the GL (WebGL2) backend lacks may appear, so a
    // shader that validates here links there: no clip distances, no immediates, no
    // 64-bit floats, no subgroup operations.
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::empty());
    validator.validate(&module).unwrap_or_else(|error| {
        panic!(
            "{name} does not validate:\n{}",
            error.emit_to_string(source)
        )
    });
    module
}

fn struct_of<'a>(module: &'a naga::Module, name: &str) -> (u32, &'a [StructMember]) {
    for (_, ty) in module.types.iter() {
        if ty.name.as_deref() == Some(name)
            && let TypeInner::Struct { members, span } = &ty.inner
        {
            return (*span, members);
        }
    }
    panic!("no struct named {name}");
}

fn offset(members: &[StructMember], name: &str) -> u32 {
    members
        .iter()
        .find(|member| member.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no member {name}"))
        .offset
}

#[test]
fn shader_has_the_entry_points_the_pipelines_use() {
    let module = compile("shader.wgsl", SHADER);
    let mut found: Vec<(&str, naga::ShaderStage)> = module
        .entry_points
        .iter()
        .map(|entry| (entry.name.as_str(), entry.stage))
        .collect();
    found.sort_by_key(|(name, _)| *name);
    assert_eq!(
        found,
        vec![
            ("fs_line", naga::ShaderStage::Fragment),
            ("fs_surface", naga::ShaderStage::Fragment),
            ("vs_main", naga::ShaderStage::Vertex),
        ]
    );
}

#[test]
fn blitter_validates() {
    let module = compile("blit.wgsl", BLIT);
    let mut found: Vec<(&str, naga::ShaderStage)> = module
        .entry_points
        .iter()
        .map(|entry| (entry.name.as_str(), entry.stage))
        .collect();
    found.sort_by_key(|(name, _)| *name);
    assert_eq!(
        found,
        vec![
            ("fs", naga::ShaderStage::Fragment),
            ("vs", naga::ShaderStage::Vertex),
        ]
    );
    let (span, members) = struct_of(&module, "U");
    // Five vec4s, the block `Presenter::prepare` writes.
    assert_eq!(span, 80);
    for (name, at) in [
        ("rect", 0),
        ("dst", 16),
        ("flags", 32),
        ("clip", 48),
        ("radii", 64),
    ] {
        assert_eq!(offset(members, name), at, "U.{name}");
    }
}

#[test]
fn shader_binds_only_uniforms_textures_and_a_sampler() {
    let module = compile("shader.wgsl", SHADER);
    let mut groups = 0;
    for (_, global) in module.global_variables.iter() {
        let binding: Option<&ResourceBinding> = global.binding.as_ref();
        let Some(binding) = binding else {
            panic!("global {:?} has no binding", global.name);
        };
        assert!(
            binding.group < 3,
            "group {} is past the three declared",
            binding.group
        );
        groups = groups.max(binding.group + 1);
        match global.space {
            AddressSpace::Uniform => {}
            AddressSpace::Handle => match module.types[global.ty].inner {
                TypeInner::Image { .. } | TypeInner::Sampler { .. } => {}
                _ => panic!("{:?} is neither a texture nor a sampler", global.name),
            },
            other => panic!("{:?} lives in {other:?}", global.name),
        }
    }
    assert_eq!(groups, 3);
    // The two rules that keep this WebGL2-safe are cheaper to state than to infer.
    assert!(!SHADER.contains("fwidth("));
    assert!(!SHADER.contains("clip_distances"));
    assert!(!SHADER.contains("workgroup_size"));
}

#[test]
fn frame_uniform_layout_matches_wgsl() {
    let module = compile("shader.wgsl", SHADER);
    let (span, members) = struct_of(&module, "Frame");
    assert_eq!(span as usize, size_of::<FrameUniforms>());
    assert_eq!(FRAME_SIZE, size_of::<FrameUniforms>());
    for (name, at) in [
        ("view", offset_of!(FrameUniforms, view)),
        ("proj", offset_of!(FrameUniforms, projection)),
        ("camera_pos", offset_of!(FrameUniforms, camera_pos)),
        ("ambient", offset_of!(FrameUniforms, ambient)),
        ("aux_color", offset_of!(FrameUniforms, aux_color)),
        ("face_color", offset_of!(FrameUniforms, face_color)),
        ("params", offset_of!(FrameUniforms, params)),
        ("planes", offset_of!(FrameUniforms, clip_planes)),
        ("lights", offset_of!(FrameUniforms, lights)),
    ] {
        assert_eq!(offset(members, name) as usize, at, "Frame.{name}");
    }

    let (span, members) = struct_of(&module, "Light");
    assert_eq!(span as usize, size_of::<GpuLight>());
    assert_eq!(offset(members, "dir") as usize, offset_of!(GpuLight, dir));
    assert_eq!(
        offset(members, "color") as usize,
        offset_of!(GpuLight, color)
    );
}

#[test]
fn draw_uniform_layout_matches_wgsl() {
    let module = compile("shader.wgsl", SHADER);
    let (span, members) = struct_of(&module, "Draw");
    assert_eq!(span as usize, size_of::<DrawUniforms>());
    assert_eq!(DRAW_SIZE, size_of::<DrawUniforms>());
    for (name, at) in [
        ("model", offset_of!(DrawUniforms, model)),
        ("diffuse", offset_of!(DrawUniforms, diffuse)),
        ("specular", offset_of!(DrawUniforms, specular)),
        ("emissive", offset_of!(DrawUniforms, emissive)),
        ("mode", offset_of!(DrawUniforms, mode)),
    ] {
        assert_eq!(offset(members, name) as usize, at, "Draw.{name}");
    }
}

#[test]
fn offsets_are_16_byte_aligned_and_256_apart() {
    // Every uniform member 16-byte aligned (std140 and WGSL agree), every block a
    // multiple of 16, and one draw's stride the 256 all three backends accept.
    for at in [
        offset_of!(FrameUniforms, view),
        offset_of!(FrameUniforms, projection),
        offset_of!(FrameUniforms, camera_pos),
        offset_of!(FrameUniforms, ambient),
        offset_of!(FrameUniforms, aux_color),
        offset_of!(FrameUniforms, face_color),
        offset_of!(FrameUniforms, params),
        offset_of!(FrameUniforms, clip_planes),
        offset_of!(FrameUniforms, lights),
        offset_of!(DrawUniforms, model),
        offset_of!(DrawUniforms, diffuse),
        offset_of!(DrawUniforms, specular),
        offset_of!(DrawUniforms, emissive),
        offset_of!(DrawUniforms, mode),
    ] {
        assert_eq!(at % 16, 0, "{at} is not 16-byte aligned");
    }
    assert_eq!(FRAME_SIZE % 16, 0);
    assert_eq!(DRAW_SIZE % 16, 0);
    assert_eq!(DRAW_STRIDE, 256);
    assert!(DRAW_STRIDE >= DRAW_SIZE as u64);
}

#[test]
fn vertex_layout_matches_reader_3d() {
    // The buffer `renderer` uploads is bytemuck::cast_slice of a slice of this type,
    // so the stride and every offset here are the type's own.
    assert_eq!(size_of::<Vertex3D>(), 36);
    assert_eq!(VERTEX_STRIDE, size_of::<Vertex3D>() as u64);
    assert_eq!(offset_of!(Vertex3D, pos), 0);
    assert_eq!(offset_of!(Vertex3D, normal), 12);
    assert_eq!(offset_of!(Vertex3D, uv), 24);
    assert_eq!(offset_of!(Vertex3D, color), 32);
    assert_eq!(VERTEX_ATTRIBUTES.len(), 4);
    let expected = [
        (0, 0, wgpu::VertexFormat::Float32x3),
        (1, 12, wgpu::VertexFormat::Float32x3),
        (2, 24, wgpu::VertexFormat::Float32x2),
        (3, 32, wgpu::VertexFormat::Unorm8x4),
    ];
    for (attribute, (location, at, format)) in VERTEX_ATTRIBUTES.iter().zip(expected) {
        assert_eq!(attribute.shader_location, location);
        assert_eq!(attribute.offset, at);
        assert_eq!(attribute.format, format);
    }
}

#[test]
fn render_target_clamps_dimensions_to_max_and_device_limit() {
    use reader_render_3d::RenderTarget;
    assert_eq!(RenderTarget::clamped_size(8192, 4096, 8192), (2048, 2048));
    assert_eq!(RenderTarget::clamped_size(1024, 4096, 512), (1024, 512));
    assert_eq!(RenderTarget::clamped_size(2048, 0, 0), (1, 1));
}
